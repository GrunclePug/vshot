//! Compile-time settings and per-backend themes. Edit and rebuild to change them.

/// Grab handle radius in logical pixels.
pub const DOT_SIZE: i32 = 4;

/// Default directory for `:w` saves with no path or a relative path.
pub const DEFAULT_DIR: &str = "~/Pictures/Screenshots";

/// Timestamp format (`strftime`) used when `:w` is given no filename.
pub const TIMESTAMP_FORMAT: &str = "Screenshot_%Y-%m-%d_%H%M%S.png";

/// Overlay visual theme. Colors are packed `0xRRGGBB`.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Theme {
    /// Selection border and grab handle color (`0xRRGGBB`).
    pub border: u32,
    /// Selection border thickness in logical pixels.
    pub border_width: i32,
    /// Status bar background color (`0xRRGGBB`).
    pub bar: u32,
    /// Status bar foreground text color (`0xRRGGBB`).
    pub text: u32,
    /// Color blended over everything outside the selection (`0xRRGGBB`).
    pub mask: u32,
    /// Blend strength for `mask`, clamped to `0.0..=1.0`.
    pub mask_alpha: f64,
}

/// Default X11 theme matching dwm's palette.
pub const X11_THEME: Theme = Theme {
    border: 0xFF00FF,
    border_width: 1,
    bar: 0x222222,
    text: 0xBBBBBB,
    mask: 0x000000,
    mask_alpha: 0.5,
};

/// Default Wayland theme matching the river/stream palette.
pub const WAYLAND_THEME: Theme = Theme {
    border: 0x5FD4C4,
    border_width: 2,
    bar: 0x0E141A,
    text: 0xE6EDF0,
    mask: 0x0E141A,
    mask_alpha: 0.5,
};
