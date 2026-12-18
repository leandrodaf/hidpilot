//! The X11 clipboard: the program that copied keeps the data and hands it to whoever
//! pastes. Offers image/png; large images go out in pieces (INCR) as ICCCM requires.

use crate::Atoms;
use anyhow::{Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// Size of each INCR piece, and the largest image sent in one go.
const CHUNK: usize = 256 * 1024;

struct Transfer {
    requestor: Window,
    property: Atom,
    offset: usize,
}

/// Takes the clipboard with `png` and serves it until another program copies something.
pub fn serve(conn: &RustConnection, screen: &Screen, atoms: &Atoms, png: Vec<u8>, time: Timestamp) -> Result<()> {
    let owner = conn.generate_id()?;
    conn.create_window(
        0,
        owner,
        screen.root,
        -10,
        -10,
        1,
        1,
        0,
        WindowClass::INPUT_ONLY,
        x11rb::COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )?;
    conn.set_selection_owner(owner, atoms.CLIPBOARD, time)?;
    if conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner != owner {
        bail!("could not take the clipboard");
    }
    eprintln!("hidpilot-shot: copied ({} KB)", png.len() / 1024);
    // Free the terminal or the launcher: the rest happens in the background.
    detach();

    let mut transfers: Vec<Transfer> = Vec::new();
    loop {
        match conn.wait_for_event()? {
            Event::SelectionClear(e) if e.selection == atoms.CLIPBOARD => return Ok(()),
            Event::SelectionRequest(e) => {
                // Old clients pass no property: use the target as the property.
                let property = if e.property == x11rb::NONE { e.target } else { e.property };
                let answered = if e.target == atoms.TARGETS {
                    let list = [atoms.TARGETS, atoms.TIMESTAMP, atoms.IMAGE_PNG];
                    conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::ATOM, &list)?;
                    true
                } else if e.target == atoms.TIMESTAMP {
                    conn.change_property32(PropMode::REPLACE, e.requestor, property, AtomEnum::INTEGER, &[time])?;
                    true
                } else if e.target == atoms.IMAGE_PNG {
                    if png.len() <= CHUNK {
                        conn.change_property8(PropMode::REPLACE, e.requestor, property, atoms.IMAGE_PNG, &png)?;
                    } else {
                        // INCR: announce the size, then a piece each time the requestor
                        // deletes the property.
                        conn.change_window_attributes(
                            e.requestor,
                            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                        )?;
                        conn.change_property32(
                            PropMode::REPLACE,
                            e.requestor,
                            property,
                            atoms.INCR,
                            &[png.len() as u32],
                        )?;
                        transfers.retain(|t| !(t.requestor == e.requestor && t.property == property));
                        transfers.push(Transfer { requestor: e.requestor, property, offset: 0 });
                    }
                    true
                } else {
                    false
                };
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: e.time,
                    requestor: e.requestor,
                    selection: e.selection,
                    target: e.target,
                    property: if answered { property } else { x11rb::NONE },
                };
                conn.send_event(false, e.requestor, EventMask::NO_EVENT, notify)?;
                conn.flush()?;
            }
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                if let Some(i) = transfers.iter().position(|t| t.requestor == e.window && t.property == e.atom) {
                    let t = &mut transfers[i];
                    let end = (t.offset + CHUNK).min(png.len());
                    // The last, empty piece tells the requestor it has everything.
                    conn.change_property8(PropMode::REPLACE, t.requestor, t.property, atoms.IMAGE_PNG, &png[t.offset..end])?;
                    if t.offset == end {
                        let _ = conn.change_window_attributes(
                            t.requestor,
                            &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
                        );
                        transfers.remove(i);
                    } else {
                        t.offset = end;
                    }
                    conn.flush()?;
                }
            }
            _ => {}
        }
    }
}

/// Lets whoever started us go on: a child keeps serving the clipboard, the parent exits.
/// The X connection is shared across the fork, and only the child uses it from here on.
fn detach() {
    match unsafe { libc::fork() } {
        0 => unsafe {
            libc::setsid();
        },
        -1 => {} // keep serving from this process
        _ => std::process::exit(0),
    }
}
