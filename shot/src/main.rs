//! hidpilot-shot: screenshot of a selected area, on X11, over any window, games included.
//!
//! The usual tools open their selector as a normal window. The window manager then gives
//! it the focus, and a game in full screen minimizes. This one never goes through the
//! window manager: it freezes the screen into an override-redirect window and grabs the
//! keyboard and the pointer while you select. The active window stays the same, and if
//! it lost its place anyway, it is brought back at the end.
//!
//! Drag to select (Ctrl+A: the whole screen). Then:
//! - Enter, Ctrl+C, a double click or the check button: copy to the clipboard;
//! - Ctrl+S or "Salvar": save in ~/Pictures/Capturas (and copy);
//! - Ctrl+Shift+S or "Salvar como": pick the file (and copy);
//! - Esc or right click: cancel.
//!
//! `hidpilot-shot --full` copies the whole screen at once, without the selector.
//!
//! After a copy the program stays in the background serving the image to whoever pastes
//! it (X11 clipboards live in the program that copied) and exits when something else is
//! copied.

mod clipboard;
mod image;

use anyhow::{Context, Result, bail};
use image::Shot;
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        INCR,
        WM_STATE,
        _NET_ACTIVE_WINDOW,
        IMAGE_PNG: b"image/png",
    }
}

const ACCENT: u32 = 0x3d_ae_e9;
const BUTTON: u32 = 0x23_26_2b;
const WHITE: u32 = 0xff_ff_ff;
const FONT: &str = "-misc-fixed-bold-r-normal--18-120-100-100-c-90-iso10646-1";
const CHAR_W: i16 = 9;
const BTN_H: u16 = 34;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Copy,
    Save,
    SaveAs,
    Cancel,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Rect {
    x: i16,
    y: i16,
    w: u16,
    h: u16,
}

impl Rect {
    fn from_points(a: (i16, i16), b: (i16, i16)) -> Rect {
        let (x0, x1) = (a.0.min(b.0), a.0.max(b.0));
        let (y0, y1) = (a.1.min(b.1), a.1.max(b.1));
        Rect { x: x0, y: y0, w: (x1 - x0) as u16, h: (y1 - y0) as u16 }
    }
    fn contains(&self, p: (i16, i16)) -> bool {
        p.0 >= self.x && p.1 >= self.y && p.0 < self.x + self.w as i16 && p.1 < self.y + self.h as i16
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("hidpilot-shot: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // One selector at a time: a second press while it is open does nothing.
    let lock_path = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("hidpilot-shot.lock");
    let lock = std::fs::File::create(&lock_path).context("lock file")?;
    if lock.try_lock().is_err() {
        return Ok(());
    }

    let (conn, screen_num) = x11rb::connect(None).context("no X display (hidpilot-shot needs X11)")?;
    let atoms = Atoms::new(&conn)?.reply()?;
    let screen = conn.setup().roots[screen_num].clone();
    let root = screen.root;
    let before = active_window(&conn, root, &atoms);

    let shot = Shot::grab(&conn, &screen)?;
    // --full: the whole screen straight to the clipboard, no selector.
    let picked = if std::env::args().any(|a| a == "--full") {
        Some((Act::Copy, Rect { x: 0, y: 0, w: shot.width, h: shot.height }, x11rb::CURRENT_TIME))
    } else {
        select(&conn, &screen, &atoms, &shot)?
    };
    drop(lock);

    let Some((act, rect, time)) = picked else {
        restore_focus(&conn, root, &atoms, before, 0);
        conn.flush()?;
        return Ok(());
    };
    restore_focus(&conn, root, &atoms, before, time);
    let png = shot.png(rect)?;
    match act {
        Act::Save => {
            let p = image::default_path()?;
            std::fs::write(&p, &png).with_context(|| format!("write {}", p.display()))?;
            eprintln!("hidpilot-shot: saved {}", p.display());
        }
        Act::SaveAs => {
            if let Some(p) = image::ask_path()? {
                std::fs::write(&p, &png).with_context(|| format!("write {}", p.display()))?;
                eprintln!("hidpilot-shot: saved {}", p.display());
            }
            // The file dialog is a normal window and took the focus.
            restore_focus(&conn, root, &atoms, before, 0);
        }
        Act::Copy | Act::Cancel => {}
    }
    clipboard::serve(&conn, &screen, &atoms, png, time)
}

/// The window the user was in (the game).
fn active_window(conn: &RustConnection, root: Window, atoms: &Atoms) -> Option<Window> {
    let r = conn.get_property(false, root, atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 0, 1).ok()?.reply().ok()?;
    r.value32()?.next().filter(|w| *w != 0)
}

/// Brings `win` back to the front if it is no longer the active window or was minimized.
fn restore_focus(conn: &RustConnection, root: Window, atoms: &Atoms, win: Option<Window>, time: Timestamp) {
    let Some(win) = win else { return };
    let iconic = conn
        .get_property(false, win, atoms.WM_STATE, atoms.WM_STATE, 0, 1)
        .ok()
        .and_then(|c| c.reply().ok())
        .and_then(|r| r.value32().and_then(|mut v| v.next()))
        == Some(3);
    if !iconic && active_window(conn, root, atoms) == Some(win) {
        return;
    }
    // As a pager (source 2) with a real server time: Mutter honors it, unlike an
    // application's request.
    let time = if time != 0 { time } else { server_time(conn, root).unwrap_or(0) };
    let ev = ClientMessageEvent::new(32, win, atoms._NET_ACTIVE_WINDOW, [2, time, 0, 0, 0]);
    let _ = conn.send_event(false, root, EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY, ev);
    let _ = conn.flush();
    eprintln!("hidpilot-shot: brought window 0x{win:x} back (was {})", if iconic { "minimized" } else { "behind" });
}

/// Current X server time, read from the PropertyNotify of a throwaway window.
fn server_time(conn: &RustConnection, root: Window) -> Result<Timestamp> {
    let w = conn.generate_id()?;
    conn.create_window(0, w, root, -1, -1, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE))?;
    conn.change_property8(PropMode::APPEND, w, AtomEnum::WM_NAME, AtomEnum::STRING, &[])?;
    conn.flush()?;
    let time = loop {
        if let Event::PropertyNotify(e) = conn.wait_for_event()? {
            if e.window == w {
                break e.time;
            }
        }
    };
    conn.destroy_window(w)?;
    Ok(time)
}

struct Ui<'a> {
    conn: &'a RustConnection,
    win: Window,
    back: Pixmap,
    bright: Pixmap,
    dim: Pixmap,
    gc_copy: Gcontext,
    gc_border: Gcontext,
    gc_btn: Gcontext,
    gc_text: Gcontext,
    gc_text_accent: Gcontext,
    gc_accent: Gcontext,
    w: u16,
    h: u16,
}

/// The selector. Returns what to do with which area, and the X time of that choice.
fn select(
    conn: &RustConnection,
    screen: &Screen,
    atoms: &Atoms,
    shot: &Shot,
) -> Result<Option<(Act, Rect, Timestamp)>> {
    let _ = atoms;
    let (w, h) = (shot.width, shot.height);
    let root = screen.root;
    let depth = screen.root_depth;

    let bright = conn.generate_id()?;
    conn.create_pixmap(depth, bright, root, w, h)?;
    let dim = conn.generate_id()?;
    conn.create_pixmap(depth, dim, root, w, h)?;
    let back = conn.generate_id()?;
    conn.create_pixmap(depth, back, root, w, h)?;
    let gc_copy = conn.generate_id()?;
    conn.create_gc(gc_copy, root, &CreateGCAux::new().graphics_exposures(0))?;
    shot.upload(conn, bright, gc_copy, depth, false)?;
    shot.upload(conn, dim, gc_copy, depth, true)?;

    let font = conn.generate_id()?;
    let font_ok = conn.open_font(font, FONT.as_bytes())?.check().is_ok() || {
        conn.open_font(font, b"fixed")?.check().is_ok()
    };
    let gc = |fg: u32, bg: u32, lw: u32| -> Result<Gcontext> {
        let g = conn.generate_id()?;
        let mut aux = CreateGCAux::new().foreground(fg).background(bg).line_width(lw).graphics_exposures(0);
        if font_ok {
            aux = aux.font(font);
        }
        conn.create_gc(g, root, &aux)?;
        Ok(g)
    };
    let ui = Ui {
        conn,
        win: conn.generate_id()?,
        back,
        bright,
        dim,
        gc_copy,
        gc_border: gc(ACCENT, BUTTON, 2)?,
        gc_btn: gc(BUTTON, BUTTON, 1)?,
        gc_text: gc(WHITE, BUTTON, 1)?,
        gc_text_accent: gc(WHITE, ACCENT, 1)?,
        gc_accent: gc(ACCENT, ACCENT, 1)?,
        w,
        h,
    };

    // Crosshair from the cursor font (XC_crosshair = 34).
    let cursor_font = conn.generate_id()?;
    conn.open_font(cursor_font, b"cursor")?;
    let cursor = conn.generate_id()?;
    conn.create_glyph_cursor(cursor, cursor_font, cursor_font, 34, 35, 0, 0, 0, 0xffff, 0xffff, 0xffff)?;

    conn.create_window(
        depth,
        ui.win,
        root,
        0,
        0,
        w,
        h,
        0,
        WindowClass::INPUT_OUTPUT,
        screen.root_visual,
        &CreateWindowAux::new()
            .override_redirect(1)
            .background_pixmap(dim)
            .cursor(cursor)
            .event_mask(
                EventMask::EXPOSURE
                    | EventMask::KEY_PRESS
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::POINTER_MOTION,
            ),
    )?;
    conn.change_property8(PropMode::REPLACE, ui.win, AtomEnum::WM_NAME, AtomEnum::STRING, b"hidpilot-shot")?;
    conn.map_window(ui.win)?;
    conn.flush()?;

    grab(conn, ui.win, cursor)?;
    let keys = Keymap::load(conn)?;

    let mut sel: Option<Rect> = None;
    let mut drag: Option<(i16, i16)> = None;
    let mut buttons: Vec<(Rect, Act)> = Vec::new();
    let mut last_click: Option<(Timestamp, (i16, i16))> = None;
    let mut dirty = true;
    let result;

    'outer: loop {
        if dirty {
            buttons = ui.render(sel, drag.is_some())?;
            dirty = false;
        }
        let mut ev = Some(conn.wait_for_event()?);
        while let Some(e) = ev {
            match e {
                Event::Expose(_) => dirty = true,
                Event::KeyPress(k) => {
                    let ctrl = u16::from(k.state) & u16::from(KeyButMask::CONTROL) != 0;
                    let shift = u16::from(k.state) & u16::from(KeyButMask::SHIFT) != 0;
                    let act = match (keys.sym(k.detail), ctrl) {
                        (Some(0xff1b), _) => Some(Act::Cancel),
                        (Some(0xff0d | 0xff8d), _) => Some(Act::Copy),
                        (Some(0x63 | 0x43), true) => Some(Act::Copy),
                        (Some(0x73 | 0x53), true) => Some(if shift { Act::SaveAs } else { Act::Save }),
                        (Some(0x61 | 0x41), true) => {
                            sel = Some(Rect { x: 0, y: 0, w, h });
                            drag = None;
                            dirty = true;
                            None
                        }
                        _ => None,
                    };
                    if let Some(a) = act {
                        result = Some((a, k.time));
                        break 'outer;
                    }
                }
                Event::ButtonPress(b) if b.detail == 1 => {
                    let p = (b.event_x, b.event_y);
                    if let Some((_, a)) = buttons.iter().find(|(r, _)| r.contains(p)) {
                        result = Some((*a, b.time));
                        break 'outer;
                    }
                    let double = last_click.is_some_and(|(t, q)| {
                        b.time.wrapping_sub(t) < 400 && (q.0 - p.0).abs() < 6 && (q.1 - p.1).abs() < 6
                    });
                    if double && sel.is_some_and(|r| r.contains(p)) {
                        result = Some((Act::Copy, b.time));
                        break 'outer;
                    }
                    last_click = Some((b.time, p));
                    drag = Some(p);
                    sel = None;
                    dirty = true;
                }
                Event::MotionNotify(m) => {
                    if let Some(s) = drag {
                        sel = Some(Rect::from_points(s, (m.event_x, m.event_y)));
                        dirty = true;
                    }
                }
                Event::ButtonRelease(b) if b.detail == 1 => {
                    if let Some(s) = drag.take() {
                        let r = Rect::from_points(s, (b.event_x, b.event_y));
                        // A click without a drag keeps a previous selection (double click).
                        sel = if r.w < 3 || r.h < 3 { None } else { Some(r) };
                        dirty = true;
                    }
                }
                Event::ButtonPress(b) if b.detail == 3 => {
                    result = Some((Act::Cancel, b.time));
                    break 'outer;
                }
                _ => {}
            }
            ev = conn.poll_for_event()?;
        }
    }

    conn.ungrab_keyboard(x11rb::CURRENT_TIME)?;
    conn.ungrab_pointer(x11rb::CURRENT_TIME)?;
    conn.destroy_window(ui.win)?;
    for p in [bright, dim, back] {
        conn.free_pixmap(p)?;
    }
    conn.flush()?;

    let Some((act, time)): Option<(Act, Timestamp)> = result else { return Ok(None) };
    if act == Act::Cancel {
        return Ok(None);
    }
    // Nothing selected: the whole screen.
    let rect = sel.filter(|r| r.w > 0 && r.h > 0).unwrap_or(Rect { x: 0, y: 0, w, h });
    Ok(Some((act, rect, time)))
}

/// Keyboard and pointer grabs. They can fail for a moment while the window maps or
/// while another program holds a grab, so try for a second.
fn grab(conn: &RustConnection, win: Window, cursor: Cursor) -> Result<()> {
    let mut kb = false;
    let mut ptr = false;
    for _ in 0..50 {
        if !kb {
            kb = conn
                .grab_keyboard(false, win, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)?
                .reply()?
                .status
                == GrabStatus::SUCCESS;
        }
        if !ptr {
            let mask = EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::POINTER_MOTION;
            ptr = conn
                .grab_pointer(false, win, mask, GrabMode::ASYNC, GrabMode::ASYNC, win, cursor, x11rb::CURRENT_TIME)?
                .reply()?
                .status
                == GrabStatus::SUCCESS;
        }
        if kb && ptr {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    conn.destroy_window(win)?;
    conn.flush()?;
    bail!("could not grab the {}", if kb { "pointer" } else { "keyboard" })
}

impl Ui<'_> {
    /// Draws the frame into the back buffer and shows it. Returns the toolbar buttons.
    fn render(&self, sel: Option<Rect>, dragging: bool) -> Result<Vec<(Rect, Act)>> {
        let c = self.conn;
        c.copy_area(self.dim, self.back, self.gc_copy, 0, 0, 0, 0, self.w, self.h)?;
        let mut buttons = Vec::new();
        match sel {
            Some(r) if r.w > 0 && r.h > 0 => {
                c.copy_area(self.bright, self.back, self.gc_copy, r.x, r.y, r.x, r.y, r.w, r.h)?;
                let b = Rectangle { x: r.x - 1, y: r.y - 1, width: r.w + 1, height: r.h + 1 };
                c.poly_rectangle(self.back, self.gc_border, &[b])?;
                // Size label above the selection (inside if there is no room).
                let label = format!(" {} x {} ", r.w, r.h);
                let ly = if r.y > 26 { r.y - 8 } else { r.y + 20 };
                self.text(self.gc_text_accent, r.x, ly, &label)?;
                if !dragging {
                    buttons = self.toolbar(r)?;
                }
            }
            _ => {
                let hint = " Arraste para selecionar    Ctrl+A: tela toda    Esc: cancelar ";
                let x = (self.w as i16 - hint.chars().count() as i16 * CHAR_W) / 2;
                self.text(self.gc_text, x, 40, hint)?;
            }
        }
        c.copy_area(self.back, self.win, self.gc_copy, 0, 0, 0, 0, self.w, self.h)?;
        c.flush()?;
        Ok(buttons)
    }

    fn toolbar(&self, r: Rect) -> Result<Vec<(Rect, Act)>> {
        let items = [
            ("\u{2713} Copiar  Ctrl+C", Act::Copy, true),
            ("Salvar  Ctrl+S", Act::Save, false),
            ("Salvar como...", Act::SaveAs, false),
            ("\u{2715}", Act::Cancel, false),
        ];
        let widths: Vec<u16> = items.iter().map(|(t, ..)| (t.chars().count() as i16 * CHAR_W + 24) as u16).collect();
        let total: i16 = widths.iter().map(|w| *w as i16 + 6).sum::<i16>() - 6;
        // Under the selection, right-aligned; above it, or inside, when there is no room.
        let bottom = r.y + r.h as i16;
        let y = if bottom + 8 + BTN_H as i16 <= self.h as i16 {
            bottom + 8
        } else if r.y - 8 - BTN_H as i16 >= 0 {
            r.y - 8 - BTN_H as i16
        } else {
            bottom - 8 - BTN_H as i16
        };
        let mut x = (r.x + r.w as i16 - total).clamp(4, (self.w as i16 - total - 4).max(4));
        let mut out = Vec::new();
        for ((label, act, primary), w) in items.iter().zip(widths) {
            let rect = Rect { x, y, w, h: BTN_H };
            let (fill, text) = if *primary { (self.gc_accent, self.gc_text_accent) } else { (self.gc_btn, self.gc_text) };
            self.conn.poly_fill_rectangle(self.back, fill, &[Rectangle { x, y, width: w, height: BTN_H }])?;
            self.text(text, x + 12, y + 23, label)?;
            out.push((rect, *act));
            x += w as i16 + 6;
        }
        Ok(out)
    }

    fn text(&self, gc: Gcontext, x: i16, y: i16, s: &str) -> Result<()> {
        let chars: Vec<Char2b> = s
            .chars()
            .take(255)
            .map(|c| {
                let u = c as u32;
                let u = if u > 0xffff { 0x3f } else { u };
                Char2b { byte1: (u >> 8) as u8, byte2: u as u8 }
            })
            .collect();
        self.conn.image_text16(self.back, gc, x, y, &chars)?;
        Ok(())
    }
}

/// Keycode -> first keysym, enough for Esc, Enter and the letters we use.
struct Keymap {
    min: u8,
    per: usize,
    syms: Vec<u32>,
}

impl Keymap {
    fn load(conn: &RustConnection) -> Result<Keymap> {
        let s = conn.setup();
        let (min, max) = (s.min_keycode, s.max_keycode);
        let r = conn.get_keyboard_mapping(min, max - min + 1)?.reply()?;
        Ok(Keymap { min, per: r.keysyms_per_keycode as usize, syms: r.keysyms })
    }
    fn sym(&self, code: u8) -> Option<u32> {
        let i = code.checked_sub(self.min)? as usize * self.per;
        self.syms.get(i).copied().filter(|s| *s != 0)
    }
}
