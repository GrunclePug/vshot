//! X11 overlay window, graphics context, input grabs, keymap lookup, and pixmap upload.

use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::xproto::{
    ConnectionExt as _, CreateGCAux, CreateWindowAux, Cursor, EventMask, Gcontext, GrabMode,
    GrabStatus, ImageFormat, KeyButMask, Keycode, Keysym, Pixmap, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;

use crate::image::{Rect, RgbaImage};

/// Crosshair glyph index in the standard X `"cursor"` font.
const XC_CROSSHAIR: u16 = 34;

/// Active X11 overlay connection, window, GC, cursor, and keyboard mapping.
pub struct Session {
    /// Underlying pure-Rust X11 connection.
    pub conn: RustConnection,
    /// Override-redirect overlay window.
    pub win: Window,
    /// Graphics context with graphics exposures disabled.
    pub gc: Gcontext,
    /// Overlay width in pixels.
    pub width: i32,
    /// Overlay height in pixels.
    pub height: i32,

    depth: u8,
    max_req_bytes: usize,
    cursor: Cursor,
    keymap: X11Keymap,
}

/// Server-reported X11 keyboard mapping for Shift/CapsLock keysym translation.
#[derive(Clone, Debug)]
pub struct X11Keymap {
    min_keycode: Keycode,
    keysyms_per_keycode: usize,
    keysyms: Vec<Keysym>,
}

impl X11Keymap {
    /// Creates a keymap table from raw `GetKeyboardMapping` values.
    pub fn new(min_keycode: Keycode, keysyms_per_keycode: usize, keysyms: Vec<Keysym>) -> Self {
        Self {
            min_keycode,
            keysyms_per_keycode,
            keysyms,
        }
    }

    /// Translates an X11 keycode and modifier bitmask into a keysym.
    pub fn keysym(&self, code: Keycode, state: KeyButMask) -> Keysym {
        if code < self.min_keycode || self.keysyms_per_keycode < 1 {
            return 0;
        }
        let idx = usize::from(code - self.min_keycode) * self.keysyms_per_keycode;
        if idx + self.keysyms_per_keycode > self.keysyms.len() {
            return 0;
        }

        let lower = self.keysyms[idx];
        let upper = if self.keysyms_per_keycode > 1 && self.keysyms[idx + 1] != 0 {
            self.keysyms[idx + 1]
        } else if (u32::from(b'a')..=u32::from(b'z')).contains(&lower) {
            lower - u32::from(b'a') + u32::from(b'A')
        } else {
            lower
        };

        let mut shift = state.contains(KeyButMask::SHIFT);
        if state.contains(KeyButMask::LOCK) && (u32::from(b'a')..=u32::from(b'z')).contains(&lower)
        {
            shift = !shift;
        }
        if shift { upper } else { lower }
    }
}

impl Session {
    /// Creates an unmapped override-redirect window covering `bounds` in root coordinates.
    ///
    /// # Errors
    ///
    /// Returns an error if allocating X11 IDs, creating the window, or querying the keymap fails.
    pub fn new(conn: RustConnection, screen_num: usize, bounds: Rect) -> Result<Self> {
        let setup = conn.setup();
        let screen = setup
            .roots
            .get(screen_num)
            .context("default X11 screen not found")?;

        let width = bounds.width();
        let height = bounds.height();
        let depth = screen.root_depth;
        let max_req_bytes = conn.maximum_request_bytes();
        let root = screen.root;
        let root_visual = screen.root_visual;
        let min_keycode = setup.min_keycode;
        let max_keycode = setup.max_keycode;

        let win = conn.generate_id().context("allocate window id")?;
        let gc = conn.generate_id().context("allocate gc id")?;

        let x = i16::try_from(bounds.min_x).context("window x overflows i16")?;
        let y = i16::try_from(bounds.min_y).context("window y overflows i16")?;
        let w = u16::try_from(width).context("window width overflows u16")?;
        let h = u16::try_from(height).context("window height overflows u16")?;

        let win_aux = CreateWindowAux::new()
            .override_redirect(1)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS);

        conn.create_window(
            depth,
            win,
            root,
            x,
            y,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            root_visual,
            &win_aux,
        )
        .context("send CreateWindow")?
        .check()
        .context("create window")?;

        // Disable graphics exposures so CopyArea redraws do not flood NoExposure events.
        let gc_aux = CreateGCAux::new().graphics_exposures(0);
        conn.create_gc(gc, win, &gc_aux).context("create GC")?;

        // Best-effort crosshair cursor from standard X cursor font; fall back to NONE on error.
        let cursor = create_crosshair_cursor(&conn).unwrap_or(x11rb::NONE);

        let count = max_keycode
            .checked_sub(min_keycode)
            .and_then(|d| d.checked_add(1))
            .context("invalid X11 keycode range")?;
        let mapping = conn
            .get_keyboard_mapping(min_keycode, count)
            .context("send GetKeyboardMapping")?
            .reply()
            .context("keyboard mapping")?;

        let keymap = X11Keymap::new(
            min_keycode,
            usize::from(mapping.keysyms_per_keycode),
            mapping.keysyms,
        );

        Ok(Self {
            conn,
            win,
            gc,
            width,
            height,
            depth,
            max_req_bytes,
            cursor,
            keymap,
        })
    }

    /// Maps the overlay window and retries pointer and keyboard grabs briefly.
    ///
    /// Retries handle the window becoming viewable and hotkey daemons releasing their grabs.
    ///
    /// # Errors
    ///
    /// Returns an error if mapping or grabbing the pointer or keyboard fails.
    pub fn map(&self) -> Result<()> {
        self.conn.map_window(self.win).context("map window")?;
        self.conn.flush().context("flush map window")?;

        let pointer_ok = retry_grab(|| {
            let reply = self
                .conn
                .grab_pointer(
                    false,
                    self.win,
                    EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE | EventMask::BUTTON1_MOTION,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                    self.win,
                    self.cursor,
                    x11rb::CURRENT_TIME,
                )?
                .reply()?;
            Ok(reply.status)
        });
        if !pointer_ok {
            bail!("could not grab pointer");
        }

        let keyboard_ok = retry_grab(|| {
            let reply = self
                .conn
                .grab_keyboard(
                    false,
                    self.win,
                    x11rb::CURRENT_TIME,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                )?
                .reply()?;
            Ok(reply.status)
        });
        if !keyboard_ok {
            bail!("could not grab keyboard");
        }

        Ok(())
    }

    /// Allocates an uninitialized window-sized server-side pixmap.
    ///
    /// # Errors
    ///
    /// Returns an error if allocating the XID or creating the pixmap fails.
    pub fn new_pixmap(&self) -> Result<Pixmap> {
        let p = self.conn.generate_id().context("allocate pixmap id")?;
        let w = u16::try_from(self.width).context("pixmap width overflows u16")?;
        let h = u16::try_from(self.height).context("pixmap height overflows u16")?;
        self.conn
            .create_pixmap(self.depth, p, self.win, w, h)
            .context("create pixmap")?;
        Ok(p)
    }

    /// Uploads `img` into a new window-sized pixmap in row bands fitting the max request size.
    ///
    /// # Errors
    ///
    /// Returns an error if the image is wider than a single X request or `PutImage` fails.
    pub fn upload_image(&self, img: &RgbaImage) -> Result<Pixmap> {
        let pixmap = self.new_pixmap()?;
        // Account for the 24-byte core PutImage header plus 4 bytes for BIG-REQUESTS.
        const PUT_IMAGE_HEADER: usize = 28;
        let width_usize = usize::try_from(self.width).expect("positive width");
        let height_usize = usize::try_from(self.height).expect("positive height");
        let stride = width_usize * 4;

        let max_payload = self.max_req_bytes.saturating_sub(PUT_IMAGE_HEADER);
        let rows = max_payload / stride;
        if rows < 1 {
            bail!("screen too wide for a single X request");
        }

        let band_rows = rows.min(height_usize);
        let mut buf = vec![0u8; stride * band_rows];
        let w_u16 = u16::try_from(self.width).context("upload width overflows u16")?;

        let mut y0 = 0usize;
        while y0 < height_usize {
            let n = rows.min(height_usize - y0);
            for y in 0..n {
                let src = img.row(u32::try_from(y0 + y).expect("row index fits u32"));
                let dst = &mut buf[y * stride..(y + 1) * stride];
                for (&s, d) in src
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst.as_chunks_mut::<4>().0.iter_mut())
                {
                    *d = [s[2], s[1], s[0], 0xff];
                }
            }
            let n_u16 = u16::try_from(n).context("band height overflows u16")?;
            let y0_i16 = i16::try_from(y0).context("band y overflows i16")?;
            self.conn
                .put_image(
                    ImageFormat::Z_PIXMAP,
                    pixmap,
                    self.gc,
                    w_u16,
                    n_u16,
                    0,
                    y0_i16,
                    0,
                    self.depth,
                    &buf[..n * stride],
                )
                .context("PutImage band")?;
            y0 += rows;
        }
        Ok(pixmap)
    }

    /// Translates an X11 key event code and modifier state into a keysym.
    pub fn keysym(&self, code: Keycode, state: KeyButMask) -> Keysym {
        self.keymap.keysym(code, state)
    }
}

fn create_crosshair_cursor(conn: &RustConnection) -> Option<Cursor> {
    let font = conn.generate_id().ok()?;
    let cursor = conn.generate_id().ok()?;
    conn.open_font(font, b"cursor").ok()?.check().ok()?;
    let created = conn
        .create_glyph_cursor(
            cursor,
            font,
            font,
            XC_CROSSHAIR,
            XC_CROSSHAIR + 1,
            0,
            0,
            0,
            0xffff,
            0xffff,
            0xffff,
        )
        .ok()
        .and_then(|c| c.check().ok())
        .is_some();
    let _ = conn.close_font(font);
    created.then_some(cursor)
}

fn retry_grab<F>(mut try_grab: F) -> bool
where
    F: FnMut() -> Result<GrabStatus>,
{
    for _ in 0..500 {
        if let Ok(GrabStatus::SUCCESS) = try_grab() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_shift_and_caps_lock_keysyms() {
        // Keycode 10: 'a', 0 (auto-uppercases to 'A')
        // Keycode 11: ';', ':'
        let km = X11Keymap::new(
            10,
            2,
            vec![u32::from(b'a'), 0, u32::from(b';'), u32::from(b':')],
        );

        assert_eq!(km.keysym(10, KeyButMask::default()), u32::from(b'a'));
        assert_eq!(km.keysym(10, KeyButMask::SHIFT), u32::from(b'A'));
        assert_eq!(km.keysym(10, KeyButMask::LOCK), u32::from(b'A'));
        assert_eq!(
            km.keysym(10, KeyButMask::SHIFT | KeyButMask::LOCK),
            u32::from(b'a')
        );

        assert_eq!(km.keysym(11, KeyButMask::default()), u32::from(b';'));
        assert_eq!(km.keysym(11, KeyButMask::SHIFT), u32::from(b':'));
        // CapsLock does not shift punctuation.
        assert_eq!(km.keysym(11, KeyButMask::LOCK), u32::from(b';'));

        // Out-of-range keycodes return 0.
        assert_eq!(km.keysym(5, KeyButMask::default()), 0);
        assert_eq!(km.keysym(99, KeyButMask::default()), 0);
    }
}
