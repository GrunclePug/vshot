//! 2D geometry, RGBA image buffers, dimming, BGRX conversion, and PNG encoding.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::config::Theme;

/// Integer 2D coordinate in pixel space.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Point {
    /// Horizontal pixel coordinate.
    pub x: i32,
    /// Vertical pixel coordinate.
    pub y: i32,
}

impl Point {
    /// Creates a new point `(x, y)`.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// Returns `self + other`.
    pub const fn add(self, other: Self) -> Self {
        Self {
            x: self.x + other.x,
            y: self.y + other.y,
        }
    }

    /// Returns `self - other`.
    pub const fn sub(self, other: Self) -> Self {
        Self {
            x: self.x - other.x,
            y: self.y - other.y,
        }
    }
}

/// Axis-aligned half-open rectangle `[min_x, max_x) x [min_y, max_y)`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Rect {
    /// Inclusive left edge.
    pub min_x: i32,
    /// Inclusive top edge.
    pub min_y: i32,
    /// Exclusive right edge.
    pub max_x: i32,
    /// Exclusive bottom edge.
    pub max_y: i32,
}

impl Rect {
    /// Empty rectangle at the origin.
    pub const EMPTY: Self = Self {
        min_x: 0,
        min_y: 0,
        max_x: 0,
        max_y: 0,
    };

    /// Creates a rectangle with explicit edges without reordering.
    pub const fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// Creates a canonical rectangle from two corner points.
    pub const fn from_points(a: Point, b: Point) -> Self {
        Self {
            min_x: a.x,
            min_y: a.y,
            max_x: b.x,
            max_y: b.y,
        }
        .canon()
    }

    /// Top-left corner `(min_x, min_y)`.
    pub const fn min(self) -> Point {
        Point::new(self.min_x, self.min_y)
    }

    /// Bottom-right exclusive corner `(max_x, max_y)`.
    pub const fn max(self) -> Point {
        Point::new(self.max_x, self.max_y)
    }

    /// Width (`max_x - min_x`), or `0` if empty.
    pub const fn width(self) -> i32 {
        if self.max_x > self.min_x {
            self.max_x - self.min_x
        } else {
            0
        }
    }

    /// Height (`max_y - min_y`), or `0` if empty.
    pub const fn height(self) -> i32 {
        if self.max_y > self.min_y {
            self.max_y - self.min_y
        } else {
            0
        }
    }

    /// Reports whether the rectangle contains no pixels.
    pub const fn is_empty(self) -> bool {
        self.min_x >= self.max_x || self.min_y >= self.max_y
    }

    /// Returns a rectangle with `min_x <= max_x` and `min_y <= max_y`.
    pub const fn canon(self) -> Self {
        let (min_x, max_x) = if self.min_x <= self.max_x {
            (self.min_x, self.max_x)
        } else {
            (self.max_x, self.min_x)
        };
        let (min_y, max_y) = if self.min_y <= self.max_y {
            (self.min_y, self.max_y)
        } else {
            (self.max_y, self.min_y)
        };
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }

    /// Reports whether `p` lies inside `[min_x, max_x) x [min_y, max_y)`.
    pub const fn contains(self, p: Point) -> bool {
        p.x >= self.min_x && p.x < self.max_x && p.y >= self.min_y && p.y < self.max_y
    }

    /// Translates the rectangle by `delta`.
    pub const fn translate(self, delta: Point) -> Self {
        Self {
            min_x: self.min_x + delta.x,
            min_y: self.min_y + delta.y,
            max_x: self.max_x + delta.x,
            max_y: self.max_y + delta.y,
        }
    }

    /// Returns the largest rectangle contained in both `self` and `other`, or [`Rect::EMPTY`].
    pub const fn intersect(self, other: Self) -> Self {
        let min_x = if self.min_x > other.min_x {
            self.min_x
        } else {
            other.min_x
        };
        let min_y = if self.min_y > other.min_y {
            self.min_y
        } else {
            other.min_y
        };
        let max_x = if self.max_x < other.max_x {
            self.max_x
        } else {
            other.max_x
        };
        let max_y = if self.max_y < other.max_y {
            self.max_y
        } else {
            other.max_y
        };
        if min_x >= max_x || min_y >= max_y {
            Self::EMPTY
        } else {
            Self {
                min_x,
                min_y,
                max_x,
                max_y,
            }
        }
    }

    /// Returns the smallest rectangle containing both `self` and `other`.
    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let min_x = if self.min_x < other.min_x {
            self.min_x
        } else {
            other.min_x
        };
        let min_y = if self.min_y < other.min_y {
            self.min_y
        } else {
            other.min_y
        };
        let max_x = if self.max_x > other.max_x {
            self.max_x
        } else {
            other.max_x
        };
        let max_y = if self.max_y > other.max_y {
            self.max_y
        } else {
            other.max_y
        };
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
        }
    }
}

/// Tightly-packed 8-bit-per-channel RGBA image (`[R, G, B, A]` per pixel).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RgbaImage {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl RgbaImage {
    /// Allocates a zero-initialized RGBA image of `width x height`.
    ///
    /// # Errors
    ///
    /// Returns an error if dimensions are zero or overflow `usize` / `i32`.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        let len = checked_byte_len(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![0; len],
        })
    }

    /// Constructs an image from pre-filled RGBA pixel bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if dimensions are invalid or `pixels.len() != width * height * 4`.
    pub fn from_raw(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self> {
        let expected = checked_byte_len(width, height)?;
        if pixels.len() != expected {
            bail!(
                "invalid RGBA buffer length: got {}, expected {} ({width}x{height})",
                pixels.len(),
                expected
            );
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Image width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Full image bounds `[0, width) x [0, height)`.
    pub fn bounds(&self) -> Rect {
        Rect::new(
            0,
            0,
            i32::try_from(self.width).expect("width validated <= i32::MAX"),
            i32::try_from(self.height).expect("height validated <= i32::MAX"),
        )
    }

    /// Row stride in bytes (`width * 4`).
    pub fn stride(&self) -> usize {
        usize::try_from(self.width).expect("width fits in usize") * 4
    }

    /// Immutable access to the RGBA pixel bytes.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Mutable access to the RGBA pixel bytes.
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }

    /// Returns a slice of row `y` (length `width * 4`).
    ///
    /// # Panics
    ///
    /// Panics if `y >= self.height()`.
    pub fn row(&self, y: u32) -> &[u8] {
        let stride = self.stride();
        let start = usize::try_from(y).expect("y fits in usize") * stride;
        &self.pixels[start..start + stride]
    }

    /// Returns a mutable slice of row `y` (length `width * 4`).
    ///
    /// # Panics
    ///
    /// Panics if `y >= self.height()`.
    pub fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let stride = self.stride();
        let start = usize::try_from(y).expect("y fits in usize") * stride;
        &mut self.pixels[start..start + stride]
    }

    /// Copies all pixels of `src` into `self` starting at `dst_origin`, clipping to bounds.
    pub fn blit(&mut self, src: &Self, dst_origin: Point) {
        let dst_rect = src.bounds().translate(dst_origin).intersect(self.bounds());
        if dst_rect.is_empty() {
            return;
        }
        let copy_w = usize::try_from(dst_rect.width()).expect("non-empty width") * 4;
        let dst_x_off = usize::try_from(dst_rect.min_x).expect("clipped >= 0") * 4;
        let src_x_off = usize::try_from(dst_rect.min_x - dst_origin.x).expect("clipped >= 0") * 4;

        for y in dst_rect.min_y..dst_rect.max_y {
            let src_y = u32::try_from(y - dst_origin.y).expect("clipped >= 0");
            let dst_y = u32::try_from(y).expect("clipped >= 0");
            let src_row = &src.row(src_y)[src_x_off..src_x_off + copy_w];
            let dst_row = &mut self.row_mut(dst_y)[dst_x_off..dst_x_off + copy_w];
            dst_row.copy_from_slice(src_row);
        }
    }
}

fn checked_byte_len(width: u32, height: u32) -> Result<usize> {
    if width == 0 || height == 0 {
        bail!("image dimensions must be non-zero ({width}x{height})");
    }
    if i32::try_from(width).is_err() || i32::try_from(height).is_err() {
        bail!("image dimensions exceed i32::MAX ({width}x{height})");
    }
    let w = usize::try_from(width).context("width overflows usize")?;
    let h = usize::try_from(height).context("height overflows usize")?;
    w.checked_mul(h)
        .and_then(|px| px.checked_mul(4))
        .context("image buffer size overflows usize")
}

/// Returns a copy of the `rect` subregion of `img` with `theme.mask` blended over it
/// at strength `theme.mask_alpha`, for drawing the dimmed area outside the selection.
///
/// # Errors
///
/// Returns an error if `rect` does not intersect `img.bounds()`.
pub fn dimmed(img: &RgbaImage, rect: Rect, theme: Theme) -> Result<RgbaImage> {
    let clipped = rect.intersect(img.bounds());
    if clipped.is_empty() {
        bail!("cannot dim empty image region");
    }

    let a = (theme.mask_alpha.clamp(0.0, 1.0) * 256.0) as u32;
    let inv_a = 256 - a;
    let mask = [
        ((theme.mask >> 16) & 0xff) * a,
        ((theme.mask >> 8) & 0xff) * a,
        (theme.mask & 0xff) * a,
        0xff * a,
    ];

    let w = u32::try_from(clipped.width()).expect("clipped width > 0");
    let h = u32::try_from(clipped.height()).expect("clipped height > 0");
    let row_bytes = usize::try_from(w).expect("w fits in usize") * 4;
    let src_x = usize::try_from(clipped.min_x).expect("clipped min_x >= 0") * 4;
    let mut pixels = vec![0u8; row_bytes * usize::try_from(h).expect("h fits in usize")];

    for y in 0..h {
        let src_y = u32::try_from(clipped.min_y).expect("min_y >= 0") + y;
        let src = &img.row(src_y)[src_x..src_x + row_bytes];
        let dst_start = usize::try_from(y).expect("y fits in usize") * row_bytes;
        let dst = &mut pixels[dst_start..dst_start + row_bytes];
        for (i, (&v, out)) in src.iter().zip(dst.iter_mut()).enumerate() {
            *out = ((u32::from(v) * inv_a + mask[i & 3]) >> 8) as u8;
        }
    }

    Ok(RgbaImage {
        width: w,
        height: h,
        pixels,
    })
}

/// Converts the `rect` subregion of `img` into `B, G, R, 0xFF` pixel bytes (4 bytes per pixel).
pub fn to_bgrx(img: &RgbaImage, rect: Rect) -> Vec<u8> {
    let clipped = rect.intersect(img.bounds());
    if clipped.is_empty() {
        return Vec::new();
    }
    let w = usize::try_from(clipped.width()).expect("clipped width > 0");
    let h = usize::try_from(clipped.height()).expect("clipped height > 0");
    let stride = w * 4;
    let src_x = usize::try_from(clipped.min_x).expect("clipped min_x >= 0") * 4;
    let mut out = vec![0u8; stride * h];

    for y in 0..h {
        let src_y = u32::try_from(clipped.min_y).expect("min_y >= 0")
            + u32::try_from(y).expect("y fits in u32");
        let src = &img.row(src_y)[src_x..src_x + stride];
        let dst = &mut out[y * stride..(y + 1) * stride];
        for (&s, d) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0.iter_mut())
        {
            *d = [s[2], s[1], s[0], 0xff];
        }
    }

    out
}

/// Encodes the `crop` subregion of `img` as an RGBA PNG into `writer`.
///
/// # Errors
///
/// Returns an error if `crop` is empty/out of bounds or PNG encoding fails.
pub fn encode_png<W: Write>(img: &RgbaImage, crop: Rect, writer: W) -> Result<()> {
    let clipped = crop.intersect(img.bounds());
    if clipped.is_empty() {
        bail!("cannot encode empty image region");
    }

    let w = u32::try_from(clipped.width()).expect("clipped width > 0");
    let h = u32::try_from(clipped.height()).expect("clipped height > 0");

    let mut encoder = png::Encoder::new(writer, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut png_writer = encoder.write_header().context("write PNG header")?;

    if clipped == img.bounds() {
        png_writer
            .write_image_data(&img.pixels)
            .context("write PNG pixel data")?;
    } else {
        let row_bytes = usize::try_from(w).expect("w fits in usize") * 4;
        let src_x = usize::try_from(clipped.min_x).expect("min_x >= 0") * 4;
        let mut stream = png_writer
            .stream_writer()
            .context("open PNG stream writer")?;
        for y in 0..h {
            let src_y = u32::try_from(clipped.min_y).expect("min_y >= 0") + y;
            let row = &img.row(src_y)[src_x..src_x + row_bytes];
            stream.write_all(row).context("write PNG row")?;
        }
        stream.finish().context("finish PNG stream")?;
    }

    png_writer.finish().context("finish PNG IEND chunk")?;
    Ok(())
}

/// Writes the `crop` subregion of `img` as a PNG file at `path`.
///
/// Removes the partial file if encoding or flushing fails.
///
/// # Errors
///
/// Returns an error if creating, writing, or flushing `path` fails.
pub fn write_png_file(path: &Path, img: &RgbaImage, crop: Rect) -> Result<()> {
    if crop.intersect(img.bounds()).is_empty() {
        bail!("cannot encode empty image region");
    }
    let file = File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut writer = BufWriter::new(file);
    let res =
        encode_png(img, crop, &mut writer).and_then(|()| writer.flush().context("flush PNG file"));
    if let Err(err) = res {
        drop(writer);
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dimmed_blends_toward_mask() {
        let img = RgbaImage::from_raw(2, 1, vec![0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0xff])
            .unwrap();
        let theme = Theme {
            border: 0,
            border_width: 1,
            bar: 0,
            text: 0,
            mask: 0x204060,
            mask_alpha: 0.5,
        };

        let black = dimmed(&img, Rect::new(1, 0, 2, 1), theme).unwrap();
        assert_eq!(black.pixels(), &[0x10, 0x20, 0x30, 0xff]);

        let full = dimmed(&img, img.bounds(), theme).unwrap();
        assert_eq!(&full.pixels()[..4], &[0x8f, 0x9f, 0xaf, 0xff]);
        assert_eq!(&full.pixels()[4..8], &[0x10, 0x20, 0x30, 0xff]);

        assert!(dimmed(&img, Rect::EMPTY, theme).is_err());
    }

    #[test]
    fn to_bgrx_swaps_red_and_blue_and_forces_opaque() {
        let img = RgbaImage::from_raw(2, 1, vec![0x11, 0x22, 0x33, 0x44, 0xaa, 0xbb, 0xcc, 0x00])
            .unwrap();
        let bgrx = to_bgrx(&img, Rect::new(1, 0, 2, 1));
        assert_eq!(bgrx, vec![0xcc, 0xbb, 0xaa, 0xff]);
    }

    #[test]
    fn encode_png_roundtrips_full_and_cropped() {
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0u8..4 {
            for x in 0u8..4 {
                pixels.extend_from_slice(&[x * 40, y * 50, (x + y) * 20, 0xff]);
            }
        }
        let img = RgbaImage::from_raw(4, 4, pixels).unwrap();

        let mut encoded = Vec::new();
        encode_png(&img, Rect::new(1, 1, 3, 4), &mut encoded).unwrap();

        let decoder = png::Decoder::new(std::io::Cursor::new(&encoded));
        let mut reader = decoder.read_info().unwrap();
        let mut decoded = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!(info.width, 2);
        assert_eq!(info.height, 3);
        assert_eq!(info.color_type, png::ColorType::Rgba);

        let expected: Vec<u8> = (1u8..4)
            .flat_map(|y| (1u8..3).flat_map(move |x| [x * 40, y * 50, (x + y) * 20, 0xff]))
            .collect();
        assert_eq!(&decoded[..info.buffer_size()], expected.as_slice());
    }

    #[test]
    fn blit_places_image_at_offset() {
        let mut dst = RgbaImage::new(4, 3).unwrap();
        let src = RgbaImage::from_raw(2, 1, vec![1, 2, 3, 255, 4, 5, 6, 255]).unwrap();
        dst.blit(&src, Point::new(1, 2));
        assert_eq!(&dst.row(2)[4..12], &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(dst.row(0), &[0; 16]);
    }
}
