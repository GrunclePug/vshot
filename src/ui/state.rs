use crate::config::DOT_SIZE;
use crate::image::{Point, Rect};

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Handle {
    None,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Body,
    New,
}

const RESIZE_HANDLES: [Handle; 8] = [
    Handle::TopLeft,
    Handle::Top,
    Handle::TopRight,
    Handle::Right,
    Handle::BottomRight,
    Handle::Bottom,
    Handle::BottomLeft,
    Handle::Left,
];

/// Interactive selection and command-line state in image coordinates.
#[derive(Clone, Debug)]
pub struct State {
    /// Clamping bounds for selections (typically the captured image bounds).
    pub bounds: Rect,
    /// Current selection rectangle, or [`Rect::EMPTY`] when none is active.
    pub selection: Rect,
    /// Whether the `:command` input mode is active.
    pub command: bool,
    /// Current command buffer text (without the leading `:`).
    pub command_buf: String,
    /// Transient feedback message (e.g. `Saved ...` or `Error: ...`).
    pub message: String,
    /// Device pixels per logical UI pixel, used for handle hit testing.
    pub scale: i32,

    active: Handle,
    anchor: Point,
    start: Rect,
}

impl State {
    /// Creates an initial state for `bounds` with scale `1`.
    pub const fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            selection: Rect::EMPTY,
            command: false,
            command_buf: String::new(),
            message: String::new(),
            scale: 1,
            active: Handle::None,
            anchor: Point::new(0, 0),
            start: Rect::EMPTY,
        }
    }

    /// Reports whether a non-empty selection is active.
    pub const fn has_selection(&self) -> bool {
        !self.selection.is_empty()
    }

    /// Clears any active selection and cancels an in-progress drag.
    pub fn clear_selection(&mut self) {
        self.selection = Rect::EMPTY;
        self.active = Handle::None;
    }

    /// Starts a drag at `p`: resizes or moves the selection when `p` hits it,
    /// otherwise clears the old selection and starts a new one.
    pub fn press(&mut self, p: Point) {
        self.message.clear();
        self.anchor = p;
        self.start = self.selection;
        self.active = self.handle_at(p);
        if self.active == Handle::None {
            self.active = Handle::New;
            self.selection = Rect::EMPTY;
        }
    }

    /// Updates the selection for pointer position `p` and reports whether it changed.
    pub fn drag(&mut self, p: Point) -> bool {
        let d = p.sub(self.anchor);
        let mut r = self.start;

        match self.active {
            Handle::None => return false,
            Handle::New => {
                // The selection spans both pointer pixels, inclusive.
                r = Rect::from_points(self.anchor, p);
                r.max_x += 1;
                r.max_y += 1;
            }
            Handle::Body => {
                r = r.translate(d);
                let sx = shift_into(r.min_x, r.max_x, self.bounds.min_x, self.bounds.max_x);
                let sy = shift_into(r.min_y, r.max_y, self.bounds.min_y, self.bounds.max_y);
                r = r.translate(Point::new(sx, sy));
            }
            handle => {
                if matches!(handle, Handle::TopLeft | Handle::Left | Handle::BottomLeft) {
                    r.min_x += d.x;
                } else if matches!(
                    handle,
                    Handle::TopRight | Handle::Right | Handle::BottomRight
                ) {
                    r.max_x += d.x;
                }

                if matches!(handle, Handle::TopLeft | Handle::Top | Handle::TopRight) {
                    r.min_y += d.y;
                } else if matches!(
                    handle,
                    Handle::BottomLeft | Handle::Bottom | Handle::BottomRight
                ) {
                    r.max_y += d.y;
                }
            }
        }

        let r = r.canon().intersect(self.bounds);
        if r == self.selection {
            return false;
        }
        self.selection = r;
        true
    }

    /// Ends the current drag interaction.
    pub fn release(&mut self) {
        self.active = Handle::None;
    }

    /// Returns the text line displayed in the bottom status bar.
    pub fn status_text(&self) -> String {
        if self.command {
            format!(":{}", self.command_buf)
        } else if !self.message.is_empty() {
            self.message.clone()
        } else if self.has_selection() {
            format!(
                "-- VISUAL --  {}x{}",
                self.selection.width(),
                self.selection.height()
            )
        } else {
            "-- NORMAL --".to_string()
        }
    }

    fn handle_at(&self, p: Point) -> Handle {
        if !self.has_selection() {
            return Handle::None;
        }
        let r = DOT_SIZE * self.scale.max(1);
        for (handle, c) in RESIZE_HANDLES
            .into_iter()
            .zip(handle_points(self.selection))
        {
            let hit = Rect::new(c.x - r, c.y - r, c.x + r + 1, c.y + r + 1);
            if hit.contains(p) {
                return handle;
            }
        }
        if self.selection.contains(p) {
            return Handle::Body;
        }
        Handle::None
    }
}

/// Returns the eight grab handle centers of `r`, starting at top-left and going clockwise.
pub const fn handle_points(r: Rect) -> [Point; 8] {
    let x0 = r.min_x;
    let y0 = r.min_y;
    let x1 = r.max_x - 1;
    let y1 = r.max_y - 1;
    let mx = (x0 + x1) / 2;
    let my = (y0 + y1) / 2;
    [
        Point::new(x0, y0),
        Point::new(mx, y0),
        Point::new(x1, y0),
        Point::new(x1, my),
        Point::new(x1, y1),
        Point::new(mx, y1),
        Point::new(x0, y1),
        Point::new(x0, my),
    ]
}

/// Returns the offset that shifts `[lo, hi)` inside `[min, max)`.
const fn shift_into(lo: i32, hi: i32, min: i32, max: i32) -> i32 {
    if lo < min {
        min - lo
    } else if hi > max {
        max - hi
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect::new(0, 0, 100, 100);

    #[test]
    fn new_selection_is_inclusive() {
        let mut s = State::new(BOUNDS);
        s.press(Point::new(30, 40));
        assert!(s.drag(Point::new(10, 20)));
        s.release();
        assert_eq!(s.selection, Rect::new(10, 20, 31, 41));
    }

    #[test]
    fn selection_reaches_screen_edge() {
        let mut s = State::new(BOUNDS);
        s.press(Point::new(50, 50));
        s.drag(Point::new(99, 99));
        assert_eq!(s.selection.max(), BOUNDS.max());
    }

    #[test]
    fn click_without_drag_clears_selection() {
        let mut s = State::new(BOUNDS);
        s.selection = Rect::new(10, 10, 20, 20);
        s.press(Point::new(80, 80));
        s.release();
        assert!(!s.has_selection());
    }

    #[test]
    fn resize_from_handle() {
        let mut s = State::new(BOUNDS);
        s.selection = Rect::new(10, 10, 50, 50);
        s.press(Point::new(49, 49)); // bottom-right handle center
        s.drag(Point::new(59, 69));
        assert_eq!(s.selection, Rect::new(10, 10, 60, 70));
    }

    #[test]
    fn resize_from_all_eight_handles() {
        let cases = [
            (
                Point::new(20, 20),
                Point::new(15, 10),
                Rect::new(15, 10, 60, 60),
            ), // TL
            (
                Point::new(39, 20),
                Point::new(50, 10),
                Rect::new(20, 10, 60, 60),
            ), // T
            (
                Point::new(59, 20),
                Point::new(70, 15),
                Rect::new(20, 15, 71, 60),
            ), // TR
            (
                Point::new(59, 39),
                Point::new(69, 99),
                Rect::new(20, 20, 70, 60),
            ), // R
            (
                Point::new(59, 59),
                Point::new(69, 79),
                Rect::new(20, 20, 70, 80),
            ), // BR
            (
                Point::new(39, 59),
                Point::new(10, 79),
                Rect::new(20, 20, 60, 80),
            ), // B
            (
                Point::new(20, 59),
                Point::new(10, 69),
                Rect::new(10, 20, 60, 70),
            ), // BL
            (
                Point::new(20, 39),
                Point::new(10, 99),
                Rect::new(10, 20, 60, 60),
            ), // L
        ];

        for (press, drag, want) in cases {
            let mut s = State::new(BOUNDS);
            s.selection = Rect::new(20, 20, 60, 60);
            s.press(press);
            s.drag(drag);
            assert_eq!(s.selection, want, "press={press:?} drag={drag:?}");
        }
    }

    #[test]
    fn resize_past_opposite_edge_flips() {
        let mut s = State::new(BOUNDS);
        s.selection = Rect::new(40, 40, 60, 60);
        s.press(Point::new(59, 49)); // right handle
        s.drag(Point::new(29, 49));
        assert_eq!(s.selection, Rect::new(30, 40, 40, 60));
    }

    #[test]
    fn move_is_clamped_to_bounds() {
        let mut s = State::new(BOUNDS);
        s.selection = Rect::new(20, 20, 40, 40);
        s.press(Point::new(30, 25));
        s.drag(Point::new(500, -500));
        assert_eq!(s.selection, Rect::new(80, 0, 100, 20));
    }

    #[test]
    fn motion_without_press_is_ignored() {
        let mut s = State::new(BOUNDS);
        assert!(!s.drag(Point::new(5, 5)));
        assert!(!s.has_selection());
    }

    #[test]
    fn hidpi_scale_expands_handle_hit_radius() {
        let mut s = State::new(BOUNDS);
        s.scale = 2; // hit radius = 4 * 2 = 8px
        s.selection = Rect::new(20, 20, 60, 60);
        // 7px outside bottom-right corner (59, 59) -> hits handle at scale 2.
        s.press(Point::new(66, 66));
        s.drag(Point::new(76, 76));
        assert_eq!(s.selection, Rect::new(20, 20, 70, 70));
    }

    #[test]
    fn status_text_reflects_mode() {
        let mut s = State::new(BOUNDS);
        assert_eq!(s.status_text(), "-- NORMAL --");

        s.selection = Rect::new(10, 20, 40, 65);
        assert_eq!(s.status_text(), "-- VISUAL --  30x45");

        s.message = "Saved /tmp/out.png".to_string();
        assert_eq!(s.status_text(), "Saved /tmp/out.png");

        s.command = true;
        s.command_buf = "wq".to_string();
        assert_eq!(s.status_text(), ":wq");
    }
}
