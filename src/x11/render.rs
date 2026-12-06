//! Server-side double-buffered X11 overlay renderer.

use anyhow::{Context, Result};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    Arc as XArc, ChangeGCAux, ConnectionExt as _, Pixmap, Rectangle as XRect,
};

use crate::config::{DOT_SIZE, X11_THEME};
use crate::image::{RgbaImage, dimmed};
use crate::ui::{BAR_HEIGHT, State, border_rects, handle_points};

use super::session::Session;

const BAR_TEXT_X: i16 = 8;
const BAR_BASELINE: i32 = 16;

/// Composes frames server-side using pre-uploaded `bright` and `dim` pixmaps into `back`.
pub struct Renderer {
    bright: Pixmap,
    dim: Pixmap,
    back: Pixmap,
    /// Vertical coordinate where the bottom status bar begins.
    pub bar_y: i32,
}

impl Renderer {
    /// Uploads bright and dimmed copies of `img` and allocates the back buffer pixmap.
    ///
    /// # Errors
    ///
    /// Returns an error if uploading pixmaps or allocating the back buffer fails.
    pub fn new(session: &Session, img: &RgbaImage) -> Result<Self> {
        let bright = session.upload_image(img).context("upload bright pixmap")?;
        let dim_img = dimmed(img, img.bounds(), X11_THEME)?;
        let dim = session
            .upload_image(&dim_img)
            .context("upload dimmed pixmap")?;
        let back = session.new_pixmap().context("create back buffer pixmap")?;
        Ok(Self {
            bright,
            dim,
            back,
            bar_y: (session.height - BAR_HEIGHT).max(0),
        })
    }

    /// Composes the dimmed background, active selection, handles, and status bar, then presents.
    ///
    /// # Errors
    ///
    /// Returns an error if any X11 drawing request or flush fails.
    pub fn draw(&self, session: &Session, state: &State) -> Result<()> {
        let conn = &session.conn;
        let gc = session.gc;
        let back = self.back;
        let theme = X11_THEME;
        let w = u16::try_from(session.width).context("window width overflows u16")?;
        let h = u16::try_from(session.height).context("window height overflows u16")?;

        conn.copy_area(self.dim, back, gc, 0, 0, 0, 0, w, h)
            .context("copy dimmed backdrop")?;

        if state.has_selection() {
            let sel = state.selection;
            let sx = i16::try_from(sel.min_x).context("selection x overflows i16")?;
            let sy = i16::try_from(sel.min_y).context("selection y overflows i16")?;
            let sw = u16::try_from(sel.width()).context("selection width overflows u16")?;
            let sh = u16::try_from(sel.height()).context("selection height overflows u16")?;

            conn.copy_area(self.bright, back, gc, sx, sy, sx, sy, sw, sh)
                .context("copy bright selection")?;

            conn.change_gc(gc, &ChangeGCAux::new().foreground(theme.border))
                .context("set border color")?;

            let mut edges = Vec::with_capacity(4);
            for edge in border_rects(sel, theme.border_width) {
                let clipped = edge.intersect(sel);
                if !clipped.is_empty() {
                    edges.push(XRect {
                        x: i16::try_from(clipped.min_x).unwrap_or(0),
                        y: i16::try_from(clipped.min_y).unwrap_or(0),
                        width: u16::try_from(clipped.width()).unwrap_or(0),
                        height: u16::try_from(clipped.height()).unwrap_or(0),
                    });
                }
            }
            if !edges.is_empty() {
                conn.poly_fill_rectangle(back, gc, &edges)
                    .context("draw selection border")?;
            }

            let rad = DOT_SIZE;
            let diam = u16::try_from(2 * rad).expect("diameter fits u16");
            let arcs: Vec<XArc> = handle_points(sel)
                .into_iter()
                .map(|c| XArc {
                    x: i16::try_from(c.x - rad).unwrap_or(0),
                    y: i16::try_from(c.y - rad).unwrap_or(0),
                    width: diam,
                    height: diam,
                    angle1: 0,
                    angle2: 360 * 64,
                })
                .collect();
            conn.poly_fill_arc(back, gc, &arcs)
                .context("draw grab handles")?;
        }

        let bar_y_i16 = i16::try_from(self.bar_y).unwrap_or(0);
        let bar_h_u16 = u16::try_from(BAR_HEIGHT).expect("BAR_HEIGHT fits u16");
        conn.change_gc(
            gc,
            &ChangeGCAux::new()
                .foreground(theme.bar)
                .background(theme.bar),
        )
        .context("set bar colors")?;
        conn.poly_fill_rectangle(
            back,
            gc,
            &[XRect {
                x: 0,
                y: bar_y_i16,
                width: w,
                height: bar_h_u16,
            }],
        )
        .context("draw status bar background")?;

        let status = state.status_text();
        let text_bytes: Vec<u8> = status
            .chars()
            .take(255)
            .map(|ch| {
                if ch.is_ascii() && (0x20..=0x7e).contains(&(ch as u32)) {
                    ch as u8
                } else {
                    b'?'
                }
            })
            .collect();
        conn.change_gc(gc, &ChangeGCAux::new().foreground(theme.text))
            .context("set text color")?;
        conn.image_text8(
            back,
            gc,
            BAR_TEXT_X,
            i16::try_from(self.bar_y + BAR_BASELINE).unwrap_or(bar_y_i16),
            &text_bytes,
        )
        .context("draw status bar text")?;

        self.present(session)
    }

    /// Blits the back buffer pixmap to the overlay window and flushes.
    ///
    /// # Errors
    ///
    /// Returns an error if `CopyArea` or flushing fails.
    pub fn present(&self, session: &Session) -> Result<()> {
        let w = u16::try_from(session.width).context("window width overflows u16")?;
        let h = u16::try_from(session.height).context("window height overflows u16")?;
        session
            .conn
            .copy_area(self.back, session.win, session.gc, 0, 0, 0, 0, w, h)
            .context("present back buffer")?;
        session.conn.flush().context("flush X11 frame")?;
        Ok(())
    }
}
