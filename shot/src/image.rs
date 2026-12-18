//! The frozen screen: grabbed once, shown dimmed and bright, cropped and encoded as PNG.

use crate::Rect;
use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;

pub struct Shot {
    pub width: u16,
    pub height: u16,
    /// 32 bits per pixel, B G R X (the X server's ZPixmap for depth 24, LSB first).
    data: Vec<u8>,
}

impl Shot {
    pub fn grab(conn: &RustConnection, screen: &Screen) -> Result<Shot> {
        let setup = conn.setup();
        if screen.root_depth != 24 && screen.root_depth != 32 {
            bail!("unsupported screen depth {}", screen.root_depth);
        }
        let bpp = setup.pixmap_formats.iter().find(|f| f.depth == screen.root_depth).map(|f| f.bits_per_pixel);
        if bpp != Some(32) || setup.image_byte_order != ImageOrder::LSB_FIRST {
            bail!("unsupported pixel format ({bpp:?} bits, {:?})", setup.image_byte_order);
        }
        let (w, h) = (screen.width_in_pixels, screen.height_in_pixels);
        let r = conn
            .get_image(ImageFormat::Z_PIXMAP, screen.root, 0, 0, w, h, !0)?
            .reply()
            .context("capture the screen")?;
        if r.data.len() < w as usize * h as usize * 4 {
            bail!("short screen image ({} bytes)", r.data.len());
        }
        Ok(Shot { width: w, height: h, data: r.data })
    }

    /// Copies the image into `pixmap`, darkened when `dim`, in requests the server accepts.
    pub fn upload(&self, conn: &RustConnection, pixmap: Pixmap, gc: Gcontext, depth: u8, dim: bool) -> Result<()> {
        let row = self.width as usize * 4;
        let max = conn.maximum_request_bytes().saturating_sub(64).max(row);
        let rows_per = (max / row).max(1);
        let mut y = 0usize;
        let mut buf = Vec::new();
        while y < self.height as usize {
            let n = rows_per.min(self.height as usize - y);
            let chunk = &self.data[y * row..(y + n) * row];
            let bytes: &[u8] = if dim {
                buf.clear();
                buf.extend(chunk.iter().map(|b| (*b as u16 * 45 / 100) as u8));
                &buf
            } else {
                chunk
            };
            conn.put_image(ImageFormat::Z_PIXMAP, pixmap, gc, self.width, n as u16, 0, y as i16, 0, depth, bytes)?;
            y += n;
        }
        Ok(())
    }

    /// The area as a PNG file.
    pub fn png(&self, r: Rect) -> Result<Vec<u8>> {
        let x0 = (r.x.max(0) as usize).min(self.width as usize);
        let y0 = (r.y.max(0) as usize).min(self.height as usize);
        let x1 = (x0 + r.w as usize).min(self.width as usize);
        let y1 = (y0 + r.h as usize).min(self.height as usize);
        let (w, h) = (x1 - x0, y1 - y0);
        if w == 0 || h == 0 {
            bail!("empty selection");
        }
        let row = self.width as usize * 4;
        let mut rgb = Vec::with_capacity(w * h * 3);
        for y in y0..y1 {
            for px in self.data[y * row + x0 * 4..y * row + x1 * 4].chunks_exact(4) {
                rgb.extend_from_slice(&[px[2], px[1], px[0]]);
            }
        }
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header()?.write_image_data(&rgb)?;
        Ok(out)
    }
}

/// ~/Pictures/Capturas (the user's pictures folder, in their language).
fn folder() -> PathBuf {
    let pictures = std::process::Command::new("xdg-user-dir")
        .arg("PICTURES")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join("Pictures"));
    pictures.join("Capturas")
}

/// captura_2026-12-18_17-35-20.png, local time.
fn file_name() -> String {
    let mut t: libc::tm = unsafe { std::mem::zeroed() };
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    unsafe { libc::localtime_r(&now, &mut t) };
    format!(
        "captura_{:04}-{:02}-{:02}_{:02}-{:02}-{:02}.png",
        t.tm_year + 1900,
        t.tm_mon + 1,
        t.tm_mday,
        t.tm_hour,
        t.tm_min,
        t.tm_sec
    )
}

/// A new file in ~/Pictures/Capturas; never overwrites one taken in the same second.
pub fn default_path() -> Result<PathBuf> {
    let dir = folder();
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let name = file_name();
    let mut p = dir.join(&name);
    let mut n = 2;
    while p.exists() {
        p = dir.join(name.replace(".png", &format!("_{n}.png")));
        n += 1;
    }
    Ok(p)
}

/// Asks where to save, with the system's file dialog. None when cancelled.
pub fn ask_path() -> Result<Option<PathBuf>> {
    let suggested = default_path()?;
    let out = std::process::Command::new("zenity")
        .args(["--file-selection", "--save", "--confirm-overwrite", "--title=Salvar captura"])
        .arg(format!("--filename={}", suggested.display()))
        .output()
        .context("zenity (the file dialog) is not installed")?;
    if !out.status.success() {
        return Ok(None);
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() {
        return Ok(None);
    }
    let mut p = PathBuf::from(s);
    if p.extension().is_none() {
        p.set_extension("png");
    }
    Ok(Some(p))
}
