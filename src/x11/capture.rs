//! X11 root-window capture, TrueColor validation, and Xinerama monitor lookup.

use anyhow::{Context, Result, bail};
use x11rb::connection::Connection;
use x11rb::protocol::xinerama::ConnectionExt as _;
use x11rb::protocol::xproto::{
    ConnectionExt as _, ImageFormat, ImageOrder, Screen, Setup, VisualClass, Window,
};
use x11rb::rust_connection::RustConnection;

use crate::image::{Point, Rect, RgbaImage};

/// Captures the current screen contents from the X11 root window.
///
/// Unless `all` is set, only the Xinerama monitor containing the pointer is captured.
/// Returns the captured RGBA image (origin `(0, 0)`) and the area it covers in root coordinates.
///
/// # Errors
///
/// Returns an error if the X server uses an unsupported pixel format or `GetImage` fails.
pub fn capture(conn: &RustConnection, screen_num: usize, all: bool) -> Result<(RgbaImage, Rect)> {
    let setup = conn.setup();
    let screen = setup
        .roots
        .get(screen_num)
        .context("default X11 screen not found")?;
    check_format(setup, screen)?;

    let mut bounds = Rect::new(
        0,
        0,
        i32::from(screen.width_in_pixels),
        i32::from(screen.height_in_pixels),
    );
    if !all && let Some(monitor) = monitor_at_pointer(conn, screen.root) {
        let clipped = monitor.intersect(bounds);
        if !clipped.is_empty() {
            bounds = clipped;
        }
    }

    let x = i16::try_from(bounds.min_x).context("capture x overflows i16")?;
    let y = i16::try_from(bounds.min_y).context("capture y overflows i16")?;
    let w = u16::try_from(bounds.width()).context("capture width overflows u16")?;
    let h = u16::try_from(bounds.height()).context("capture height overflows u16")?;

    let reply = conn
        .get_image(ImageFormat::Z_PIXMAP, screen.root, x, y, w, h, u32::MAX)
        .context("send GetImage")?
        .reply()
        .context("GetImage reply")?;

    let img = decode_zpixmap_bgrx(u32::from(w), u32::from(h), &reply.data)?;
    Ok((img, bounds))
}

/// Validates that the X server uses 24- or 32-bit LSB-first TrueColor packed into 32bpp pixels.
///
/// # Errors
///
/// Returns an error describing the incompatible X server configuration.
pub fn check_format(setup: &Setup, screen: &Screen) -> Result<()> {
    if setup.image_byte_order != ImageOrder::LSB_FIRST {
        bail!("unsupported X server: MSB-first image byte order");
    }
    if screen.root_depth != 24 && screen.root_depth != 32 {
        bail!(
            "unsupported root depth {} (need 24 or 32)",
            screen.root_depth
        );
    }
    for fmt in &setup.pixmap_formats {
        if fmt.depth == screen.root_depth && fmt.bits_per_pixel != 32 {
            bail!(
                "unsupported pixmap format: {} bits per pixel",
                fmt.bits_per_pixel
            );
        }
    }
    if let Some(visual) = screen
        .allowed_depths
        .iter()
        .find(|d| d.depth == screen.root_depth)
        .and_then(|d| d.visuals.iter().find(|v| v.visual_id == screen.root_visual))
    {
        if visual.class != VisualClass::TRUE_COLOR && visual.class != VisualClass::DIRECT_COLOR {
            bail!("unsupported root visual class {:?}", visual.class);
        }
        if visual.red_mask != 0x00ff_0000
            || visual.green_mask != 0x0000_ff00
            || visual.blue_mask != 0x0000_00ff
        {
            bail!(
                "unsupported root visual channel masks: R={:#x} G={:#x} B={:#x}",
                visual.red_mask,
                visual.green_mask,
                visual.blue_mask
            );
        }
    }
    Ok(())
}

/// Decodes a 32bpp LSB-first ZPixmap (`B, G, R, X`) buffer into an opaque [`RgbaImage`].
///
/// # Errors
///
/// Returns an error if `data` is shorter than `width * height * 4` or dimensions are invalid.
pub fn decode_zpixmap_bgrx(width: u32, height: u32, data: &[u8]) -> Result<RgbaImage> {
    let mut img = RgbaImage::new(width, height)?;
    let needed = img.pixels().len();
    if data.len() < needed {
        bail!("short image reply from X server");
    }
    for (dst, &src) in img
        .pixels_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(data[..needed].as_chunks::<4>().0.iter())
    {
        *dst = [src[2], src[1], src[0], 0xff];
    }
    Ok(img)
}

fn monitor_at_pointer(conn: &RustConnection, root: Window) -> Option<Rect> {
    let active = conn.xinerama_is_active().ok()?.reply().ok()?;
    if active.state == 0 {
        return None;
    }
    let screens = conn.xinerama_query_screens().ok()?.reply().ok()?;
    let ptr = conn.query_pointer(root).ok()?.reply().ok()?;
    let p = Point::new(i32::from(ptr.root_x), i32::from(ptr.root_y));

    for info in &screens.screen_info {
        let r = Rect::new(
            i32::from(info.x_org),
            i32::from(info.y_org),
            i32::from(info.x_org) + i32::from(info.width),
            i32::from(info.y_org) + i32::from(info.height),
        );
        if r.contains(p) {
            return Some(r);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_bgrx_zpixmap_to_opaque_rgba() {
        let raw = [0x33, 0x22, 0x11, 0x00, 0xcc, 0xbb, 0xaa, 0x55];
        let img = decode_zpixmap_bgrx(2, 1, &raw).unwrap();
        assert_eq!(
            img.pixels(),
            &[0x11, 0x22, 0x33, 0xff, 0xaa, 0xbb, 0xcc, 0xff]
        );
    }

    #[test]
    fn rejects_short_zpixmap_reply() {
        let err = decode_zpixmap_bgrx(2, 1, &[0; 7]).unwrap_err();
        assert!(err.to_string().contains("short image reply"));
    }

    #[test]
    fn validates_x11_truecolor_formats() {
        use x11rb::protocol::xproto::{BackingStore, Depth, Format, Visualtype};

        let make_setup =
            |order: ImageOrder, depth: u8, bpp: u8, red_mask: u32| -> (Setup, Screen) {
                let screen = Screen {
                    root: 1,
                    default_colormap: 1,
                    white_pixel: 0xffffff,
                    black_pixel: 0,
                    current_input_masks: Default::default(),
                    width_in_pixels: 1920,
                    height_in_pixels: 1080,
                    width_in_millimeters: 500,
                    height_in_millimeters: 300,
                    min_installed_maps: 1,
                    max_installed_maps: 1,
                    root_visual: 42,
                    backing_stores: BackingStore::NOT_USEFUL,
                    save_unders: false,
                    root_depth: depth,
                    allowed_depths: vec![Depth {
                        depth,
                        visuals: vec![Visualtype {
                            visual_id: 42,
                            class: VisualClass::TRUE_COLOR,
                            bits_per_rgb_value: 8,
                            colormap_entries: 256,
                            red_mask,
                            green_mask: 0x0000_ff00,
                            blue_mask: 0x0000_00ff,
                        }],
                    }],
                };
                let setup = Setup {
                    status: 1,
                    protocol_major_version: 11,
                    protocol_minor_version: 0,
                    length: 0,
                    release_number: 0,
                    resource_id_base: 0,
                    resource_id_mask: 0,
                    motion_buffer_size: 0,
                    maximum_request_length: 65535,
                    image_byte_order: order,
                    bitmap_format_bit_order: order,
                    bitmap_format_scanline_unit: 32,
                    bitmap_format_scanline_pad: 32,
                    min_keycode: 8,
                    max_keycode: 255,
                    vendor: Vec::new(),
                    pixmap_formats: vec![Format {
                        depth,
                        bits_per_pixel: bpp,
                        scanline_pad: 32,
                    }],
                    roots: vec![screen.clone()],
                };
                (setup, screen)
            };

        let (ok24_s, ok24_scr) = make_setup(ImageOrder::LSB_FIRST, 24, 32, 0x00ff_0000);
        assert!(check_format(&ok24_s, &ok24_scr).is_ok());

        let (ok32_s, ok32_scr) = make_setup(ImageOrder::LSB_FIRST, 32, 32, 0x00ff_0000);
        assert!(check_format(&ok32_s, &ok32_scr).is_ok());

        let (msb_s, msb_scr) = make_setup(ImageOrder::MSB_FIRST, 24, 32, 0x00ff_0000);
        assert!(check_format(&msb_s, &msb_scr).is_err());

        let (d16_s, d16_scr) = make_setup(ImageOrder::LSB_FIRST, 16, 16, 0x00ff_0000);
        assert!(check_format(&d16_s, &d16_scr).is_err());

        let (bpp24_s, bpp24_scr) = make_setup(ImageOrder::LSB_FIRST, 24, 24, 0x00ff_0000);
        assert!(check_format(&bpp24_s, &bpp24_scr).is_err());

        let (mask_s, mask_scr) = make_setup(ImageOrder::LSB_FIRST, 24, 32, 0x0000_00ff);
        assert!(check_format(&mask_s, &mask_scr).is_err());
    }
}
