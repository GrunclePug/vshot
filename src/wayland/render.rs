//! Software rendering of the Wayland selection overlay and status bar into BGRX buffers.

use noto_sans_mono_bitmap::{FontWeight, RasterHeight, get_raster};

use crate::config::{DOT_SIZE, Theme, WAYLAND_THEME};
use crate::image::{Point, Rect};
use crate::ui::{BAR_HEIGHT, State, border_rects, handle_points};

const BAR_TEXT_X: i32 = 8;

/// Precomputed buffers and metadata needed to paint one Wayland output overlay.
pub struct OverlayFrame<'a> {
    /// Width of the destination buffer in physical pixels.
    pub width: i32,
    /// Height of the destination buffer in physical pixels.
    pub height: i32,
    /// Unmodified output pixels in `B, G, R, X` byte order.
    pub bright: &'a [u8],
    /// Dimmed output pixels in `B, G, R, X` byte order.
    pub dim: &'a [u8],
    /// Output area within the owning `App` image coordinates.
    pub view_rect: Rect,
    /// Integer UI scale factor for borders, handles, and status bar.
    pub scale: i32,
    /// Whether this output displays the bottom status bar.
    pub has_bar: bool,
}

/// Renders one view's overlay frame into a `B, G, R, X` buffer (`width * 4` stride).
///
/// # Panics
///
/// Panics if `frame.width` or `frame.height` is negative, or if `dst`, `frame.bright`, or
/// `frame.dim` is shorter than `frame.width * frame.height * 4`.
pub fn paint_overlay(dst: &mut [u8], frame: &OverlayFrame<'_>, state: &State) {
    let scale = frame.scale.max(1);
    let theme = WAYLAND_THEME;
    let stride = usize::try_from(frame.width).expect("positive width") * 4;
    let mut canvas = Canvas {
        pix: dst,
        stride,
        width: frame.width,
        height: frame.height,
    };

    canvas.pix[..frame.dim.len()].copy_from_slice(frame.dim);

    if state.has_selection() {
        // Selection translated into this output's buffer coordinates; may extend past edges.
        let sel = state
            .selection
            .translate(Point::new(-frame.view_rect.min_x, -frame.view_rect.min_y));
        let vis = sel.intersect(canvas.bounds());
        if !vis.is_empty() {
            let x0 = usize::try_from(vis.min_x).expect("clipped >= 0") * 4;
            let x1 = usize::try_from(vis.max_x).expect("clipped >= 0") * 4;
            for y in vis.min_y..vis.max_y {
                let row = usize::try_from(y).expect("clipped >= 0") * canvas.stride;
                canvas.pix[row + x0..row + x1].copy_from_slice(&frame.bright[row + x0..row + x1]);
            }
        }

        for edge in border_rects(sel, theme.border_width * scale) {
            canvas.fill(edge.intersect(sel), theme.border);
        }
        for center in handle_points(sel) {
            canvas.circle(center, DOT_SIZE * scale, theme.border);
        }
    }

    if !frame.has_bar {
        return;
    }

    let bar_h = BAR_HEIGHT * scale;
    let bar_y = (frame.height - bar_h).max(0);
    canvas.fill(Rect::new(0, bar_y, frame.width, frame.height), theme.bar);
    canvas.text(
        &state.status_text(),
        BAR_TEXT_X * scale,
        bar_y,
        bar_h,
        scale,
        theme,
    );
}

struct Canvas<'a> {
    pix: &'a mut [u8],
    stride: usize,
    width: i32,
    height: i32,
}

impl Canvas<'_> {
    const fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    fn set(&mut self, x: i32, y: i32, rgb: u32) {
        let i = usize::try_from(y).expect("y in bounds") * self.stride
            + usize::try_from(x).expect("x in bounds") * 4;
        let [b, g, r, _] = rgb.to_le_bytes();
        self.pix[i..i + 4].copy_from_slice(&[b, g, r, 0xff]);
    }

    fn fill(&mut self, rect: Rect, rgb: u32) {
        let r = rect.intersect(self.bounds());
        if r.is_empty() {
            return;
        }
        let [b, g, red, _] = rgb.to_le_bytes();
        let bgrx = [b, g, red, 0xff];
        let x0 = usize::try_from(r.min_x).expect("clipped >= 0") * 4;
        let x1 = usize::try_from(r.max_x).expect("clipped >= 0") * 4;
        for y in r.min_y..r.max_y {
            let row = usize::try_from(y).expect("clipped >= 0") * self.stride;
            for px in self.pix[row + x0..row + x1].as_chunks_mut::<4>().0 {
                *px = bgrx;
            }
        }
    }

    fn circle(&mut self, center: Point, radius: i32, rgb: u32) {
        let r2 = i64::from(radius) * i64::from(radius);
        let b = Rect::new(
            center.x - radius,
            center.y - radius,
            center.x + radius + 1,
            center.y + radius + 1,
        )
        .intersect(self.bounds());
        for y in b.min_y..b.max_y {
            let dy = i64::from(y - center.y);
            for x in b.min_x..b.max_x {
                let dx = i64::from(x - center.x);
                if dx * dx + dy * dy <= r2 {
                    self.set(x, y, rgb);
                }
            }
        }
    }

    fn text(&mut self, text: &str, start_x: i32, bar_y: i32, bar_h: i32, scale: i32, theme: Theme) {
        // Use native 16px at 1x, native 32px at 2x, and integer-scaled 16px for 3x+.
        let (raster_height, pixel_scale) = if scale == 2 {
            (RasterHeight::Size32, 1)
        } else {
            (RasterHeight::Size16, scale)
        };

        let glyph_h =
            i32::try_from(raster_height.val()).expect("glyph height fits in i32") * pixel_scale;
        let top_y = bar_y + (bar_h - glyph_h) / 2;
        let mut cursor_x = start_x;

        for ch in text.chars() {
            let glyph = get_raster(ch, FontWeight::Regular, raster_height)
                .or_else(|| get_raster('?', FontWeight::Regular, raster_height));
            let Some(raster) = glyph else {
                continue;
            };
            let advance =
                i32::try_from(raster.width()).expect("glyph width fits in i32") * pixel_scale;
            if cursor_x >= self.width {
                break;
            }
            for (gy, row) in raster.rows().enumerate() {
                let py = top_y + i32::try_from(gy).expect("gy fits in i32") * pixel_scale;
                for (gx, &intensity) in row.iter().enumerate() {
                    if intensity == 0 {
                        continue;
                    }
                    let px = cursor_x + i32::try_from(gx).expect("gx fits in i32") * pixel_scale;
                    let color = blend_rgb(theme.bar, theme.text, intensity);
                    if pixel_scale == 1 {
                        if px >= 0 && px < self.width && py >= 0 && py < self.height {
                            self.set(px, py, color);
                        }
                    } else {
                        self.fill(Rect::new(px, py, px + pixel_scale, py + pixel_scale), color);
                    }
                }
            }
            cursor_x += advance;
        }
    }
}

fn blend_rgb(bg: u32, fg: u32, alpha: u8) -> u32 {
    let a = u32::from(alpha);
    let inv = 255 - a;
    let r = (((fg >> 16) & 0xff) * a + ((bg >> 16) & 0xff) * inv + 127) / 255;
    let g = (((fg >> 8) & 0xff) * a + ((bg >> 8) & 0xff) * inv + 127) / 255;
    let b = ((fg & 0xff) * a + (bg & 0xff) * inv + 127) / 255;
    (r << 16) | (g << 8) | b
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{RgbaImage, dimmed, to_bgrx};

    fn pixel_rgb(buf: &[u8], width: i32, x: i32, y: i32) -> u32 {
        let i = (y as usize) * (width as usize) * 4 + (x as usize) * 4;
        (u32::from(buf[i + 2]) << 16) | (u32::from(buf[i + 1]) << 8) | u32::from(buf[i])
    }

    #[test]
    fn paints_dimmed_background_selection_border_and_bar() {
        let w = 200;
        let h = 100;
        let img =
            RgbaImage::from_raw(w as u32, h as u32, vec![0xff; (w * h * 4) as usize]).unwrap();
        let rect = img.bounds();
        let bright = to_bgrx(&img, rect);
        let dim = to_bgrx(&dimmed(&img, rect, WAYLAND_THEME).unwrap(), rect);

        let mut state = State::new(rect);
        state.selection = Rect::new(40, 20, 120, 60);

        let mut out = vec![0u8; (w * h * 4) as usize];
        let frame = OverlayFrame {
            width: w,
            height: h,
            bright: &bright,
            dim: &dim,
            view_rect: rect,
            scale: 1,
            has_bar: true,
        };
        paint_overlay(&mut out, &frame, &state);

        // Outside selection is dimmed (not pure white 0xFFFFFF).
        assert_ne!(pixel_rgb(&out, w, 5, 5), 0xFFFFFF);
        // Inside selection (away from border/handles) is bright white.
        assert_eq!(pixel_rgb(&out, w, 80, 40), 0xFFFFFF);
        // Selection border uses WAYLAND_THEME.border.
        assert_eq!(pixel_rgb(&out, w, 60, 20), WAYLAND_THEME.border);
        // Bottom status bar background uses WAYLAND_THEME.bar (right side away from text).
        assert_eq!(pixel_rgb(&out, w, 195, 95), WAYLAND_THEME.bar);
        // Left side of status bar has non-background text pixels rendered.
        let bar_has_text =
            (8..120).any(|x| (76..100).any(|y| pixel_rgb(&out, w, x, y) != WAYLAND_THEME.bar));
        assert!(bar_has_text, "expected status bar text pixels");
    }

    #[test]
    fn hides_status_bar_when_inactive() {
        let w = 64;
        let h = 64;
        let img =
            RgbaImage::from_raw(w as u32, h as u32, vec![0xff; (w * h * 4) as usize]).unwrap();
        let rect = img.bounds();
        let bright = to_bgrx(&img, rect);
        let dim = to_bgrx(&dimmed(&img, rect, WAYLAND_THEME).unwrap(), rect);
        let state = State::new(rect);

        let mut out = vec![0u8; (w * h * 4) as usize];
        let frame = OverlayFrame {
            width: w,
            height: h,
            bright: &bright,
            dim: &dim,
            view_rect: rect,
            scale: 1,
            has_bar: false,
        };
        paint_overlay(&mut out, &frame, &state);

        assert_eq!(out, dim);
    }
}
