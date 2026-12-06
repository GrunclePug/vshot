//! Wayland `wl_shm` pixel format layouts and row decoding into tightly-packed RGBA.

use anyhow::{Result, bail};
use wayland_client::protocol::wl_shm;

use crate::image::RgbaImage;

/// Describes how a supported `wl_shm` format stores 8-bit or 10-bit RGB channels.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PixelLayout {
    /// Bytes per source pixel (3 or 4).
    pub bytes_per_pixel: usize,
    /// Byte offset (when `!deep`) or bit shift in LE `u32` (when `deep`) for red.
    r: usize,
    /// Byte offset (when `!deep`) or bit shift in LE `u32` (when `deep`) for green.
    g: usize,
    /// Byte offset (when `!deep`) or bit shift in LE `u32` (when `deep`) for blue.
    b: usize,
    /// Whether this is a 2:10:10:10 packed 32-bit little-endian format.
    deep: bool,
}

impl PixelLayout {
    /// Returns the layout for a supported `wl_shm::Format`, or `None` if unsupported.
    pub const fn from_shm_format(format: wl_shm::Format) -> Option<Self> {
        match format {
            wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => Some(Self {
                bytes_per_pixel: 4,
                r: 2,
                g: 1,
                b: 0,
                deep: false,
            }),
            wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => Some(Self {
                bytes_per_pixel: 4,
                r: 0,
                g: 1,
                b: 2,
                deep: false,
            }),
            wl_shm::Format::Rgba8888 | wl_shm::Format::Rgbx8888 => Some(Self {
                bytes_per_pixel: 4,
                r: 3,
                g: 2,
                b: 1,
                deep: false,
            }),
            wl_shm::Format::Bgra8888 | wl_shm::Format::Bgrx8888 => Some(Self {
                bytes_per_pixel: 4,
                r: 1,
                g: 2,
                b: 3,
                deep: false,
            }),
            wl_shm::Format::Rgb888 => Some(Self {
                bytes_per_pixel: 3,
                r: 2,
                g: 1,
                b: 0,
                deep: false,
            }),
            wl_shm::Format::Bgr888 => Some(Self {
                bytes_per_pixel: 3,
                r: 0,
                g: 1,
                b: 2,
                deep: false,
            }),
            wl_shm::Format::Argb2101010 | wl_shm::Format::Xrgb2101010 => Some(Self {
                bytes_per_pixel: 4,
                r: 20,
                g: 10,
                b: 0,
                deep: true,
            }),
            wl_shm::Format::Abgr2101010 | wl_shm::Format::Xbgr2101010 => Some(Self {
                bytes_per_pixel: 4,
                r: 0,
                g: 10,
                b: 20,
                deep: true,
            }),
            _ => None,
        }
    }

    /// Decodes a row of source pixels in `src` into opaque `[R, G, B, 0xFF]` bytes in `dst`.
    ///
    /// Decodes `min(dst.len() / 4, src.len() / self.bytes_per_pixel)` pixels.
    pub fn decode_row(self, dst: &mut [u8], src: &[u8]) {
        if self.deep {
            for (out, &chunk) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0.iter())
            {
                let v = u32::from_le_bytes(chunk);
                // Keep the top 8 of each channel's 10 bits.
                *out = [
                    (v >> (self.r + 2)) as u8,
                    (v >> (self.g + 2)) as u8,
                    (v >> (self.b + 2)) as u8,
                    0xff,
                ];
            }
        } else {
            for (out, chunk) in dst
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.chunks_exact(self.bytes_per_pixel))
            {
                *out = [chunk[self.r], chunk[self.g], chunk[self.b], 0xff];
            }
        }
    }
}

/// Decodes an entire `wl_shm` capture buffer into an opaque [`RgbaImage`].
///
/// Handles arbitrary row strides (`stride >= width * layout.bytes_per_pixel`) and
/// vertically inverted (`y_invert = true`) screencopy frames.
///
/// # Errors
///
/// Returns an error if dimensions are invalid, `stride` is too small, or `raw` is truncated.
pub fn decode_shm_image(
    width: u32,
    height: u32,
    stride: u32,
    layout: PixelLayout,
    y_invert: bool,
    raw: &[u8],
) -> Result<RgbaImage> {
    let min_stride = u64::from(width) * (layout.bytes_per_pixel as u64);
    if width == 0 || height == 0 || u64::from(stride) < min_stride {
        bail!("bad capture size {width}x{height}, stride {stride}");
    }
    let stride_usize = usize::try_from(stride)?;
    let height_usize = usize::try_from(height)?;
    let needed = stride_usize
        .checked_mul(height_usize)
        .ok_or_else(|| anyhow::anyhow!("capture buffer size overflow"))?;
    if raw.len() < needed {
        bail!("truncated capture buffer: got {}, need {needed}", raw.len());
    }

    let mut img = RgbaImage::new(width, height)?;
    let row_src_len = usize::try_from(width)? * layout.bytes_per_pixel;
    for y in 0..height {
        let src_y = if y_invert { height - 1 - y } else { y };
        let src_start = usize::try_from(src_y)? * stride_usize;
        let src_row = &raw[src_start..src_start + row_src_len];
        layout.decode_row(img.row_mut(y), src_row);
    }
    Ok(img)
}

/// Returns the human-readable DRM fourcc code for a raw `wl_shm` format integer.
pub fn format_name(raw: u32) -> String {
    match raw {
        0 => return "AR24".to_string(),
        1 => return "XR24".to_string(),
        _ => {}
    }
    let bytes = raw.to_le_bytes();
    if bytes.iter().all(|&b| (0x20..=0x7e).contains(&b)) {
        String::from_utf8(bytes.to_vec()).expect("ASCII bytes are valid UTF-8")
    } else {
        format!("{raw:#x}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_all_supported_shm_formats() {
        let want = [0x11u8, 0x22, 0x33, 0xff];
        // 10-bit channels whose top 8 bits are 0x11, 0x22, and 0x33.
        const R10: u32 = (0x11 << 2) | 1;
        const G10: u32 = (0x22 << 2) | 2;
        const B10: u32 = (0x33 << 2) | 3;

        let cases: &[(wl_shm::Format, Vec<u8>)] = &[
            (wl_shm::Format::Xrgb8888, vec![0x33, 0x22, 0x11, 0x00]),
            (wl_shm::Format::Argb8888, vec![0x33, 0x22, 0x11, 0x80]),
            (wl_shm::Format::Xbgr8888, vec![0x11, 0x22, 0x33, 0x00]),
            (wl_shm::Format::Abgr8888, vec![0x11, 0x22, 0x33, 0x80]),
            (wl_shm::Format::Rgbx8888, vec![0x00, 0x33, 0x22, 0x11]),
            (wl_shm::Format::Rgba8888, vec![0x80, 0x33, 0x22, 0x11]),
            (wl_shm::Format::Bgrx8888, vec![0x00, 0x11, 0x22, 0x33]),
            (wl_shm::Format::Bgra8888, vec![0x80, 0x11, 0x22, 0x33]),
            (wl_shm::Format::Rgb888, vec![0x33, 0x22, 0x11]),
            (wl_shm::Format::Bgr888, vec![0x11, 0x22, 0x33]),
            (
                wl_shm::Format::Xrgb2101010,
                ((R10 << 20) | (G10 << 10) | B10).to_le_bytes().to_vec(),
            ),
            (
                wl_shm::Format::Argb2101010,
                ((3 << 30) | (R10 << 20) | (G10 << 10) | B10)
                    .to_le_bytes()
                    .to_vec(),
            ),
            (
                wl_shm::Format::Xbgr2101010,
                ((B10 << 20) | (G10 << 10) | R10).to_le_bytes().to_vec(),
            ),
            (
                wl_shm::Format::Abgr2101010,
                ((3 << 30) | (B10 << 20) | (G10 << 10) | R10)
                    .to_le_bytes()
                    .to_vec(),
            ),
        ];

        for (format, pixel) in cases {
            let layout = PixelLayout::from_shm_format(*format)
                .unwrap_or_else(|| panic!("missing layout for {format:?}"));
            assert_eq!(pixel.len(), layout.bytes_per_pixel, "format={format:?}");

            // Two pixels back-to-back so a wrong stride/size fails on the second pixel.
            let mut src = Vec::with_capacity(pixel.len() * 2);
            src.extend_from_slice(pixel);
            src.extend_from_slice(pixel);

            let mut dst = [0u8; 8];
            layout.decode_row(&mut dst, &src);
            assert_eq!(&dst[0..4], &want, "first pixel format={format:?}");
            assert_eq!(&dst[4..8], &want, "second pixel format={format:?}");
        }
    }

    #[test]
    fn formats_fourcc_names() {
        assert_eq!(format_name(wl_shm::Format::Argb8888 as u32), "AR24");
        assert_eq!(format_name(wl_shm::Format::Xrgb8888 as u32), "XR24");
        assert_eq!(format_name(wl_shm::Format::Bgr888 as u32), "BG24");
        assert_eq!(format_name(0x0000_0102), "0x102");
    }

    #[test]
    fn decodes_padded_stride_and_y_invert() {
        // 2x2 BGR888 (3 bpp = 6 bytes/row) padded to stride = 8 bytes/row.
        // Row 0: red, green + 2 padding bytes
        // Row 1: blue, white + 2 padding bytes
        let layout = PixelLayout::from_shm_format(wl_shm::Format::Bgr888).unwrap();
        let raw = [
            0xff, 0x00, 0x00, 0x00, 0xff, 0x00, 0xde, 0xad, // row 0
            0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xbe, 0xef, // row 1
        ];

        let normal = decode_shm_image(2, 2, 8, layout, false, &raw).unwrap();
        assert_eq!(
            normal.row(0),
            &[0xff, 0x00, 0x00, 0xff, 0x00, 0xff, 0x00, 0xff]
        );
        assert_eq!(
            normal.row(1),
            &[0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]
        );

        let flipped = decode_shm_image(2, 2, 8, layout, true, &raw).unwrap();
        assert_eq!(flipped.row(0), normal.row(1));
        assert_eq!(flipped.row(1), normal.row(0));
    }
}
