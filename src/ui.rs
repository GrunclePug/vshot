//! Display-independent application state, vim-style input handling, and file/clipboard output.

mod input;
mod output;
mod state;

pub use input::parse_command;
pub use output::{clean_path, expand_home, resolve_path};
pub use state::{State, handle_points};

use crate::image::{Point, Rect, RgbaImage};

/// Height of the status bar along the bottom edge, in logical pixels.
pub const BAR_HEIGHT: i32 = 24;

/// X11 / XKB keysym value.
pub type Keysym = u32;

/// Keysym for BackSpace.
pub const KEY_BACKSPACE: Keysym = 0xff08;
/// Keysym for Return.
pub const KEY_RETURN: Keysym = 0xff0d;
/// Keysym for Escape.
pub const KEY_ESCAPE: Keysym = 0xff1b;
/// Keysym for keypad Enter.
pub const KEY_KP_ENTER: Keysym = 0xff8d;

/// Interactive screenshot controller owned by a display backend.
#[derive(Debug)]
pub struct App {
    /// Selection, command-line, and status message state.
    pub state: State,
    /// Full captured image that selection and export operate on.
    pub image: RgbaImage,
    clipboard: Vec<String>,
    quit: bool,
}

impl App {
    /// Creates an `App` for `image` using `clipboard` as the command that accepts PNG bytes on stdin.
    pub fn new(image: RgbaImage, clipboard: Vec<String>) -> Self {
        let bounds = image.bounds();
        Self {
            state: State::new(bounds),
            image,
            clipboard,
            quit: false,
        }
    }

    /// Reports whether the user has finished (copied, saved with `:wq`/`:x`, or quit).
    pub const fn done(&self) -> bool {
        self.quit
    }

    /// Handles a primary button press at `p` and reports whether a redraw is needed.
    ///
    /// Backends should ignore presses on the status bar before calling this method.
    pub fn press(&mut self, p: Point) -> bool {
        self.state.press(p);
        true
    }

    /// Handles pointer motion at `p` and reports whether a redraw is needed.
    pub fn drag(&mut self, p: Point) -> bool {
        self.state.drag(p)
    }

    /// Handles a primary button release.
    pub fn release(&mut self) {
        self.state.release();
    }

    /// Region that `:w` and `y` export: the active selection, or the full capture if none.
    pub fn target_rect(&self) -> Rect {
        if self.state.has_selection() {
            self.state.selection
        } else {
            self.image.bounds()
        }
    }
}

/// Returns the four edges of a border of width `w` lying inside `r`.
pub const fn border_rects(r: Rect, w: i32) -> [Rect; 4] {
    [
        Rect::new(r.min_x, r.min_y, r.max_x, r.min_y + w),
        Rect::new(r.min_x, r.max_y - w, r.max_x, r.max_y),
        Rect::new(r.min_x, r.min_y, r.min_x + w, r.max_y),
        Rect::new(r.max_x - w, r.min_y, r.max_x, r.max_y),
    ]
}
