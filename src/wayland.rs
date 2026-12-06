//! Wayland backend for wlroots-style compositors (`wlr-screencopy`, `wlr-layer-shell`, `wp-viewporter`).

pub mod format;
pub mod render;
pub mod xkb;

use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{
            PointerEvent, PointerEventKind, PointerHandler, cursor_shape::CursorShapeManager,
        },
    },
    shell::{
        WaylandSurface,
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
    },
    shm::{
        Shm, ShmHandler,
        raw::RawPool,
        slot::{Buffer, SlotPool},
    },
};
use wayland_client::{
    Connection, Proxy, QueueHandle, WEnum,
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::wp::{
    cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::config::WAYLAND_THEME;
use crate::image::{Point, Rect, RgbaImage, dimmed, to_bgrx};
use crate::ui::{App, BAR_HEIGHT};

use self::format::{PixelLayout, decode_shm_image, format_name};
use self::render::{OverlayFrame, paint_overlay};
use self::xkb::Keymap;

/// Clipboard command used on Wayland.
pub const CLIPBOARD_CMD: &[&str] = &["wl-copy", "--type", "image/png"];

const BTN_LEFT: u32 = 0x110; // Linux evdev BTN_LEFT
const SLOT_ALIGN: usize = 64; // matches smithay-client-toolkit SlotPool::new_slot alignment

/// Runs `vshot` on the Wayland compositor named by `$WAYLAND_DISPLAY` (falling back to `wayland-0`).
///
/// # Errors
///
/// Returns an error if connecting to the compositor, binding required protocols,
/// capturing outputs, or presenting overlays fails.
pub fn run(all: bool) -> Result<()> {
    let conn = connect_wayland().context("connect to Wayland compositor")?;
    let (globals, mut event_queue) =
        registry_queue_init::<WaylandState>(&conn).context("initialize Wayland registry")?;
    let qh = event_queue.handle();

    let mut missing = Vec::new();
    let compositor = match CompositorState::bind(&globals, &qh) {
        Ok(c) => Some(c),
        Err(_) => {
            missing.push("wl_compositor");
            None
        }
    };
    let shm = match Shm::bind(&globals, &qh) {
        Ok(s) => Some(s),
        Err(_) => {
            missing.push("wl_shm");
            None
        }
    };
    let seat_state = SeatState::new(&globals, &qh);
    let has_seat = seat_state.seats().next().is_some();
    if !has_seat {
        missing.push("wl_seat");
    }
    let layer_shell = match LayerShell::bind(&globals, &qh) {
        Ok(l) => Some(l),
        Err(_) => {
            missing.push("wlr-layer-shell");
            None
        }
    };
    let screencopy = match globals.bind::<ZwlrScreencopyManagerV1, _, _>(&qh, 1..=3, NoEvents) {
        Ok(s) => Some(s),
        Err(_) => {
            missing.push("wlr-screencopy");
            None
        }
    };
    let viewporter = match globals.bind::<WpViewporter, _, _>(&qh, 1..=1, NoEvents) {
        Ok(v) => Some(v),
        Err(_) => {
            missing.push("wp-viewporter");
            None
        }
    };

    if !missing.is_empty() {
        bail!("compositor does not support {}", missing.join(", "));
    }

    let compositor = compositor.expect("checked missing globals");
    let shm = shm.expect("checked missing globals");
    let layer_shell = layer_shell.expect("checked missing globals");
    let screencopy = screencopy.expect("checked missing globals");
    let viewporter = viewporter.expect("checked missing globals");
    let cursor_shape = CursorShapeManager::bind(&globals, &qh).ok();

    let mut state = WaylandState {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        seat_state,
        shm,
        cursor_shape,

        all,
        pointers: Vec::new(),
        keyboards: Vec::new(),

        capture: None,
        apps: Vec::new(),
        views: Vec::new(),
        fatal_error: None,
    };

    // Roundtrip twice to receive initial wl_output, xdg_output, and wl_seat capability events.
    event_queue
        .roundtrip(&mut state)
        .context("initial Wayland roundtrip")?;
    event_queue
        .roundtrip(&mut state)
        .context("secondary Wayland roundtrip")?;
    state.check_fatal()?;

    let mut outputs = Vec::new();
    for wl_output in state.output_state.outputs() {
        let info = state
            .output_state
            .info(&wl_output)
            .ok_or_else(|| anyhow!("missing metadata for advertised wl_output"))?;
        outputs.push(OutputSnapshot {
            wl_output,
            label: info.name.unwrap_or_else(|| info.id.to_string()),
            logical_position: info.logical_position,
            logical_size: info.logical_size,
            scale_factor: info.scale_factor.max(1),
            transform: info.transform,
        });
    }

    if outputs.is_empty() {
        bail!("no outputs");
    }

    // Capture every output before creating any overlay surface so overlays never appear in shots.
    let mut shots = Vec::with_capacity(outputs.len());
    for output in &outputs {
        let img = capture_output(&mut event_queue, &mut state, &screencopy, &qh, output)?;
        shots.push(img);
    }

    // Create fullscreen overlay layer surfaces on every output and wait for configure.
    for (output, shot) in outputs.iter().zip(shots.iter()) {
        let surface = compositor.create_surface(&qh);
        let layer = layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("vshot"),
            Some(&output.wl_output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        let viewport = viewporter.get_viewport(layer.wl_surface(), &qh, NoEvents);
        layer.commit();

        let (fallback_logical_w, fallback_logical_h) = fallback_logical_size(output, shot);

        state.views.push(View {
            output_pos: output.logical_position,
            layer,
            viewport,
            logical_w: 0,
            logical_h: 0,
            fallback_logical_w,
            fallback_logical_h,
            configured: false,
            app_idx: None,
            rect: Rect::EMPTY,
            bright: Vec::new(),
            dim: Vec::new(),
            scale: 1,
            pool: None,
            buffers: [None, None],
            dirty: false,
            waiting_frame: false,
        });
    }

    while state.views.iter().any(|v| !v.configured) {
        conn.flush().context("flush Wayland connection")?;
        event_queue
            .blocking_dispatch(&mut state)
            .context("wait for layer-shell configure")?;
        state.check_fatal()?;
    }

    assign_apps(&mut state, shots)?;

    loop {
        state.draw_all(&qh)?;
        conn.flush().context("flush Wayland connection")?;
        if state.done() {
            return Ok(());
        }
        event_queue
            .blocking_dispatch(&mut state)
            .context("dispatch Wayland events")?;
        state.check_fatal()?;
        if state.done() {
            return Ok(());
        }
    }
}

fn connect_wayland() -> Result<Connection> {
    let has_socket = std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty());
    let has_display = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    if has_socket || has_display {
        return Connection::connect_to_env().map_err(anyhow::Error::from);
    }

    // Match the original Go behavior when `--backend wayland` is forced without
    // WAYLAND_DISPLAY set: try `$XDG_RUNTIME_DIR/wayland-0`.
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| anyhow!("XDG_RUNTIME_DIR is not set"))?;
    let path = PathBuf::from(runtime_dir).join("wayland-0");
    let stream =
        UnixStream::connect(&path).with_context(|| format!("connect to {}", path.display()))?;
    Connection::from_socket(stream).map_err(anyhow::Error::from)
}

fn fallback_logical_size(output: &OutputSnapshot, shot: &RgbaImage) -> (u32, u32) {
    if let Some((w, h)) = output.logical_size
        && w > 0
        && h > 0
    {
        return (
            u32::try_from(w).expect("w > 0"),
            u32::try_from(h).expect("h > 0"),
        );
    }
    let scale = u32::try_from(output.scale_factor.max(1)).expect("scale >= 1");
    (
        (shot.width() / scale).max(1),
        (shot.height() / scale).max(1),
    )
}

struct OutputSnapshot {
    wl_output: wl_output::WlOutput,
    label: String,
    logical_position: Option<(i32, i32)>,
    logical_size: Option<(i32, i32)>,
    scale_factor: i32,
    transform: wl_output::Transform,
}

struct CaptureState {
    format: Option<(wl_shm::Format, PixelLayout)>,
    width: u32,
    height: u32,
    stride: u32,
    offered: Vec<String>,
    y_invert: bool,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

impl CaptureState {
    fn new() -> Self {
        Self {
            format: None,
            width: 0,
            height: 0,
            stride: 0,
            offered: Vec::new(),
            y_invert: false,
            buffer_done: false,
            ready: false,
            failed: false,
        }
    }
}

fn capture_output(
    event_queue: &mut wayland_client::EventQueue<WaylandState>,
    state: &mut WaylandState,
    screencopy: &ZwlrScreencopyManagerV1,
    qh: &QueueHandle<WaylandState>,
    output: &OutputSnapshot,
) -> Result<RgbaImage> {
    if output.transform != wl_output::Transform::Normal {
        bail!(
            "output {}: rotated or flipped outputs are not supported",
            output.label
        );
    }

    state.capture = Some(CaptureState::new());
    let frame = screencopy.capture_output(0, &output.wl_output, qh, ScreencopyFrameData);
    let version = screencopy.version();

    // Version 3 lists every offered format and terminates with `buffer_done`.
    // Earlier versions emit a single `buffer` event.
    loop {
        let done = {
            let cap = state.capture.as_ref().expect("capture state active");
            cap.failed || cap.buffer_done || (!cap.offered.is_empty() && version < 3)
        };
        if done {
            break;
        }
        event_queue
            .blocking_dispatch(state)
            .context("wait for screencopy buffer offer")?;
        state.check_fatal()?;
    }

    let (shm_format, layout, width, height, stride) = {
        let cap = state.capture.as_ref().expect("capture state active");
        if cap.failed {
            frame.destroy();
            state.capture = None;
            bail!("output {}: capture failed", output.label);
        }
        let Some((fmt, layout)) = cap.format else {
            let offered = cap.offered.join(", ");
            frame.destroy();
            state.capture = None;
            bail!(
                "output {}: no supported shm capture format (compositor offered: {offered})",
                output.label
            );
        };
        let min_stride = u64::from(cap.width) * (layout.bytes_per_pixel as u64);
        if cap.width == 0 || cap.height == 0 || u64::from(cap.stride) < min_stride {
            let (w, h, st) = (cap.width, cap.height, cap.stride);
            frame.destroy();
            state.capture = None;
            bail!(
                "output {}: bad capture size {w}x{h}, stride {st}",
                output.label
            );
        }
        (fmt, layout, cap.width, cap.height, cap.stride)
    };

    let pool_len = checked_shm_pool_len(
        usize::try_from(stride).context("capture stride overflows usize")?,
        usize::try_from(height).context("capture height overflows usize")?,
    )
    .with_context(|| format!("output {}", output.label))?;

    let mut pool = RawPool::new(pool_len, &state.shm)
        .with_context(|| format!("output {}: create capture shm pool", output.label))?;
    let buffer = pool.create_buffer(
        0,
        i32::try_from(width).context("capture width overflows i32")?,
        i32::try_from(height).context("capture height overflows i32")?,
        i32::try_from(stride).context("capture stride overflows i32")?,
        shm_format,
        NoEvents,
        qh,
    );
    frame.copy(&buffer);

    loop {
        let done = {
            let cap = state.capture.as_ref().expect("capture state active");
            cap.ready || cap.failed
        };
        if done {
            break;
        }
        event_queue
            .blocking_dispatch(state)
            .context("wait for screencopy ready")?;
        state.check_fatal()?;
    }

    let cap = state.capture.take().expect("capture state active");
    if cap.failed {
        buffer.destroy();
        frame.destroy();
        bail!("output {}: capture failed", output.label);
    }

    let img = decode_shm_image(width, height, stride, layout, cap.y_invert, pool.mmap())
        .with_context(|| format!("output {}", output.label))?;

    buffer.destroy();
    frame.destroy();
    Ok(img)
}

/// Validates that `a * b` fits in `i32` (the `wl_shm.create_pool` protocol limit) and `usize`.
fn checked_shm_pool_len(a: usize, b: usize) -> Result<usize> {
    let total = a
        .checked_mul(b)
        .ok_or_else(|| anyhow!("shm pool size overflow"))?;
    if total == 0 {
        bail!("shm pool size must be non-zero");
    }
    i32::try_from(total).context("shm pool size exceeds Wayland i32 limit")?;
    Ok(total)
}

/// Computes the 64-byte-aligned double-buffer `SlotPool` size for an `Xrgb8888` overlay so
/// both slots fit without triggering an internal pool resize/doubling that could exceed `i32`.
fn checked_overlay_pool_len(width: i32, height: i32) -> Result<usize> {
    let w = usize::try_from(width).context("overlay width negative")?;
    let h = usize::try_from(height).context("overlay height negative")?;
    let stride = w
        .checked_mul(4)
        .ok_or_else(|| anyhow!("overlay stride overflow"))?;
    let frame_bytes = checked_shm_pool_len(stride, h)?;
    let aligned_slot = frame_bytes
        .checked_next_multiple_of(SLOT_ALIGN)
        .ok_or_else(|| anyhow!("aligned overlay slot size overflow"))?;
    checked_shm_pool_len(aligned_slot, 2)
}

fn assign_apps(state: &mut WaylandState, shots: Vec<RgbaImage>) -> Result<()> {
    let clipboard: Vec<String> = CLIPBOARD_CMD.iter().map(|s| (*s).to_string()).collect();

    if !state.all {
        for (i, shot) in shots.into_iter().enumerate() {
            let rect = shot.bounds();
            let app = App::new(shot, clipboard.clone());
            let app_idx = state.apps.len();
            state.apps.push(ManagedApp::new(app));
            attach_view(
                &mut state.views[i],
                &mut state.apps[app_idx].app,
                app_idx,
                rect,
                &state.shm,
            )?;
        }
        return Ok(());
    }

    let mut positions = Vec::with_capacity(state.views.len());
    for view in &state.views {
        let Some(pos) = view.output_pos else {
            bail!("--all needs xdg-output support from the compositor");
        };
        positions.push(pos);
    }

    let ratio = f64::from(shots[0].width()) / f64::from(state.views[0].logical_w);
    let mut rects = Vec::with_capacity(shots.len());
    let mut union = Rect::EMPTY;

    for (i, (shot, view)) in shots.iter().zip(state.views.iter()).enumerate() {
        let r = f64::from(shot.width()) / f64::from(view.logical_w);
        if (r - ratio).abs() > 0.01 {
            bail!("--all needs every output at the same scale");
        }
        let (ox, oy) = positions[i];
        let origin = Point::new(
            (f64::from(ox) * ratio).round() as i32,
            (f64::from(oy) * ratio).round() as i32,
        );
        let rect = shot.bounds().translate(origin);
        union = union.union(rect);
        rects.push(rect);
    }

    let composite_w = u32::try_from(union.width()).context("composite width invalid")?;
    let composite_h = u32::try_from(union.height()).context("composite height invalid")?;
    let mut composite = RgbaImage::new(composite_w, composite_h)?;
    let offset = Point::new(-union.min_x, -union.min_y);

    for (rect, shot) in rects.iter_mut().zip(shots.iter()) {
        *rect = rect.translate(offset);
        composite.blit(shot, rect.min());
    }

    let app = App::new(composite, clipboard);
    state.apps.push(ManagedApp::new(app));
    for (view, rect) in state.views.iter_mut().zip(rects) {
        attach_view(view, &mut state.apps[0].app, 0, rect, &state.shm)?;
    }

    Ok(())
}

fn attach_view(
    view: &mut View,
    app: &mut App,
    app_idx: usize,
    rect: Rect,
    shm: &Shm,
) -> Result<()> {
    let scale = ((f64::from(rect.width()) / f64::from(view.logical_w)).round() as i32).max(1);
    view.app_idx = Some(app_idx);
    view.rect = rect;
    view.scale = scale;
    app.state.scale = scale;
    view.bright = to_bgrx(&app.image, rect);
    let dim_img = dimmed(&app.image, rect, WAYLAND_THEME)?;
    view.dim = to_bgrx(&dim_img, dim_img.bounds());

    let pool_len = checked_overlay_pool_len(rect.width(), rect.height())?;
    let pool = SlotPool::new(pool_len, shm).context("create overlay shm pool")?;
    view.pool = Some(pool);
    view.buffers = [None, None];
    view.dirty = true;
    Ok(())
}

struct ManagedApp<P = wl_pointer::WlPointer> {
    app: App,
    drag_owner: Option<P>,
}

impl<P: Clone + PartialEq> ManagedApp<P> {
    fn new(app: App) -> Self {
        Self {
            app,
            drag_owner: None,
        }
    }

    fn try_press(&mut self, owner: &P, pt: Point) -> bool {
        if self.drag_owner.is_some() {
            return false;
        }
        self.app.press(pt);
        self.drag_owner = Some(owner.clone());
        true
    }

    fn drag_if_owned(&mut self, owner: &P, pt: Point) -> bool {
        if self.drag_owner.as_ref() != Some(owner) {
            return false;
        }
        self.app.drag(pt)
    }

    fn release_if_owned(&mut self, owner: &P) {
        if self.drag_owner.as_ref() == Some(owner) {
            self.app.release();
            self.drag_owner = None;
        }
    }
}

struct View {
    output_pos: Option<(i32, i32)>,
    layer: LayerSurface,
    viewport: WpViewport,
    logical_w: u32,
    logical_h: u32,
    fallback_logical_w: u32,
    fallback_logical_h: u32,
    configured: bool,
    app_idx: Option<usize>,
    rect: Rect,
    bright: Vec<u8>,
    dim: Vec<u8>,
    scale: i32,
    pool: Option<SlotPool>,
    buffers: [Option<Buffer>; 2],
    dirty: bool,
    waiting_frame: bool,
}

impl View {
    fn app_point(&self, px: f64, py: f64) -> Point {
        if self.logical_w == 0 || self.logical_h == 0 {
            return self.rect.min();
        }
        let x = (px * f64::from(self.rect.width()) / f64::from(self.logical_w)).floor() as i32;
        let y = (py * f64::from(self.rect.height()) / f64::from(self.logical_h)).floor() as i32;
        self.rect.min().add(Point::new(x, y))
    }

    fn on_bar(&self, px: f64, py: f64, has_bar: bool) -> bool {
        has_bar
            && (self.app_point(px, py).y - self.rect.min_y)
                >= self.rect.height() - BAR_HEIGHT * self.scale
    }
}

struct SeatPointer {
    seat: wl_seat::WlSeat,
    pointer: wl_pointer::WlPointer,
    cursor_dev: Option<WpCursorShapeDeviceV1>,
    pointer_view: Option<usize>,
    last_view: Option<usize>,
    px: f64,
    py: f64,
    press_app: Option<usize>,
}

struct SeatKeyboard {
    seat: wl_seat::WlSeat,
    keyboard: wl_keyboard::WlKeyboard,
    keymap: Keymap,
    focused_view: Option<usize>,
    last_view: Option<usize>,
}

/// Resolves which view a seat's commands target: its current hovered pointer view, else the
/// last view that seat's pointer entered, else that seat's keyboard focus / last keyboard view.
fn resolve_seat_target(
    pointer_view: Option<usize>,
    last_pointer_view: Option<usize>,
    keyboard_focus: Option<usize>,
    last_keyboard_view: Option<usize>,
) -> Option<usize> {
    pointer_view
        .or(last_pointer_view)
        .or(keyboard_focus)
        .or(last_keyboard_view)
}

struct WaylandState {
    registry_state: RegistryState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    cursor_shape: Option<CursorShapeManager>,

    all: bool,
    pointers: Vec<SeatPointer>,
    keyboards: Vec<SeatKeyboard>,

    capture: Option<CaptureState>,
    apps: Vec<ManagedApp>,
    views: Vec<View>,
    fatal_error: Option<anyhow::Error>,
}

impl WaylandState {
    fn check_fatal(&mut self) -> Result<()> {
        if let Some(err) = self.fatal_error.take() {
            return Err(err);
        }
        Ok(())
    }

    fn done(&self) -> bool {
        self.apps.iter().any(|slot| slot.app.done())
    }

    fn seat_active_view(&self, seat: &wl_seat::WlSeat) -> Option<usize> {
        let ptr = self.pointers.iter().find(|p| &p.seat == seat);
        let kbd = self.keyboards.iter().find(|k| &k.seat == seat);
        resolve_seat_target(
            ptr.and_then(|p| p.pointer_view),
            ptr.and_then(|p| p.last_view),
            kbd.and_then(|k| k.focused_view),
            kbd.and_then(|k| k.last_view),
        )
    }

    fn has_bar(&self, view_idx: usize) -> bool {
        if self.all {
            return true;
        }
        self.pointers
            .iter()
            .map(|p| &p.seat)
            .chain(self.keyboards.iter().map(|k| &k.seat))
            .any(|seat| self.seat_active_view(seat) == Some(view_idx))
    }

    fn mark_view_dirty(&mut self, view_idx: Option<usize>) {
        if let Some(idx) = view_idx
            && let Some(v) = self.views.get_mut(idx)
        {
            v.dirty = true;
        }
    }

    fn view_index_for_surface(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.views
            .iter()
            .position(|v| v.layer.wl_surface() == surface)
    }

    fn redraw_app(&mut self, app_idx: usize) {
        for view in &mut self.views {
            if view.app_idx == Some(app_idx) {
                view.dirty = true;
            }
        }
    }

    fn draw_all(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        for idx in 0..self.views.len() {
            let has_bar = self.has_bar(idx);
            let view = &mut self.views[idx];
            if !view.dirty || view.waiting_frame {
                continue;
            }
            let Some(app_idx) = view.app_idx else {
                continue;
            };
            let Some(pool) = view.pool.as_mut() else {
                continue;
            };

            let w = view.rect.width();
            let h = view.rect.height();
            let stride = w * 4;

            // Reuse one of two persistent double buffers when released by the compositor.
            let mut chosen: Option<usize> = None;
            for (slot_idx, slot) in view.buffers.iter_mut().enumerate() {
                if slot.is_none() {
                    let (buffer, _) = pool
                        .create_buffer(w, h, stride, wl_shm::Format::Xrgb8888)
                        .context("allocate overlay buffer")?;
                    *slot = Some(buffer);
                }
                if let Some(buf) = slot.as_ref()
                    && buf.canvas(pool).is_some()
                {
                    chosen = Some(slot_idx);
                    break;
                }
            }

            let Some(slot_idx) = chosen else {
                continue; // both buffers busy; wait for wl_buffer.release
            };

            let buf = view.buffers[slot_idx].as_ref().expect("buffer initialized");
            let canvas = buf.canvas(pool).expect("checked canvas availability");
            let app_state = &self.apps[app_idx].app.state;
            let frame = OverlayFrame {
                width: w,
                height: h,
                bright: &view.bright,
                dim: &view.dim,
                view_rect: view.rect,
                scale: view.scale,
                has_bar,
            };
            paint_overlay(canvas, &frame, app_state);

            let surface = view.layer.wl_surface();
            buf.attach_to(surface).context("attach overlay buffer")?;
            surface.damage_buffer(0, 0, w, h);
            surface.frame(qh, FrameCallbackData(surface.clone()));
            view.layer.commit();
            view.dirty = false;
            view.waiting_frame = true;
        }
        Ok(())
    }
}

/// Marker user data for Wayland objects whose events require no handling.
struct NoEvents;

impl Dispatch2<ZwlrScreencopyManagerV1, WaylandState> for NoEvents {
    fn event(
        &self,
        _: &mut WaylandState,
        _: &ZwlrScreencopyManagerV1,
        _: <ZwlrScreencopyManagerV1 as Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
    }
}

impl Dispatch2<WpViewporter, WaylandState> for NoEvents {
    fn event(
        &self,
        _: &mut WaylandState,
        _: &WpViewporter,
        _: <WpViewporter as Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
    }
}

impl Dispatch2<WpViewport, WaylandState> for NoEvents {
    fn event(
        &self,
        _: &mut WaylandState,
        _: &WpViewport,
        _: <WpViewport as Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
    }
}

impl Dispatch2<wl_buffer::WlBuffer, WaylandState> for NoEvents {
    fn event(
        &self,
        _: &mut WaylandState,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
    }
}

struct ScreencopyFrameData;

impl Dispatch2<ZwlrScreencopyFrameV1, WaylandState> for ScreencopyFrameData {
    fn event(
        &self,
        state: &mut WaylandState,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
        let Some(cap) = state.capture.as_mut() else {
            return;
        };
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer {
                format,
                width,
                height,
                stride,
            } => {
                let raw = match format {
                    WEnum::Value(f) => f as u32,
                    WEnum::Unknown(u) => u,
                };
                cap.offered.push(format_name(raw));
                if cap.format.is_none()
                    && let WEnum::Value(fmt) = format
                    && let Some(layout) = PixelLayout::from_shm_format(fmt)
                {
                    cap.format = Some((fmt, layout));
                    cap.width = width;
                    cap.height = height;
                    cap.stride = stride;
                }
            }
            zwlr_screencopy_frame_v1::Event::Flags { flags } => {
                let parsed = match flags {
                    WEnum::Value(f) => f,
                    WEnum::Unknown(bits) => {
                        zwlr_screencopy_frame_v1::Flags::from_bits_truncate(bits)
                    }
                };
                cap.y_invert = parsed.contains(zwlr_screencopy_frame_v1::Flags::YInvert);
            }
            zwlr_screencopy_frame_v1::Event::Ready { .. } => {
                cap.ready = true;
            }
            zwlr_screencopy_frame_v1::Event::Failed => {
                cap.failed = true;
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => {
                cap.buffer_done = true;
            }
            _ => {}
        }
    }
}

struct KeyboardUserData;

impl Dispatch2<wl_keyboard::WlKeyboard, WaylandState> for KeyboardUserData {
    fn event(
        &self,
        state: &mut WaylandState,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &Connection,
        _: &QueueHandle<WaylandState>,
    ) {
        let Some(kbd_idx) = state.keyboards.iter().position(|k| &k.keyboard == keyboard) else {
            return;
        };
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if format != WEnum::Value(wl_keyboard::KeymapFormat::XkbV1) {
                    return;
                }
                if let Err(err) = state.keyboards[kbd_idx].keymap.load_fd(fd, size) {
                    state.fatal_error = Some(err.context("keymap"));
                }
            }
            wl_keyboard::Event::Enter { surface, .. } => {
                let seat = state.keyboards[kbd_idx].seat.clone();
                let prev_active = state.seat_active_view(&seat);
                let entered = state.view_index_for_surface(&surface);
                state.keyboards[kbd_idx].focused_view = entered;
                if entered.is_some() {
                    state.keyboards[kbd_idx].last_view = entered;
                }
                let next_active = state.seat_active_view(&seat);
                if prev_active != next_active {
                    state.mark_view_dirty(prev_active);
                    state.mark_view_dirty(next_active);
                }
            }
            wl_keyboard::Event::Leave { surface, .. } => {
                if state.view_index_for_surface(&surface) == state.keyboards[kbd_idx].focused_view {
                    state.keyboards[kbd_idx].focused_view = None;
                }
            }
            wl_keyboard::Event::Key {
                key,
                state: key_state,
                ..
            } => {
                if key_state != WEnum::Value(wl_keyboard::KeyState::Pressed)
                    || state.views.is_empty()
                {
                    return;
                }
                let seat = state.keyboards[kbd_idx].seat.clone();
                let view_idx = match state.seat_active_view(&seat) {
                    Some(idx) => idx,
                    None => {
                        state.keyboards[kbd_idx].last_view = Some(0);
                        state.mark_view_dirty(Some(0));
                        0
                    }
                };
                let Some(app_idx) = state.views[view_idx].app_idx else {
                    return;
                };
                if let Some(sym) = state.keyboards[kbd_idx].keymap.keysym(key) {
                    state.apps[app_idx].app.key(sym);
                    state.redraw_app(app_idx);
                }
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.keyboards[kbd_idx].keymap.set_modifiers(
                    mods_depressed,
                    mods_latched,
                    mods_locked,
                    group,
                );
            }
            _ => {}
        }
    }
}

impl CompositorHandler for WaylandState {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _: u32,
    ) {
        if let Some(idx) = self.view_index_for_surface(surface) {
            self.views[idx].waiting_frame = false;
        }
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for WaylandState {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl LayerShellHandler for WaylandState {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        self.fatal_error = Some(anyhow!("overlay closed by the compositor"));
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        let Some(view) = self.views.iter_mut().find(|v| &v.layer == layer) else {
            return;
        };
        let w = if configure.new_size.0 > 0 {
            configure.new_size.0
        } else {
            view.fallback_logical_w
        };
        let h = if configure.new_size.1 > 0 {
            configure.new_size.1
        } else {
            view.fallback_logical_h
        };
        if w == 0 || h == 0 {
            self.fatal_error = Some(anyhow!("compositor configured zero-sized overlay"));
            return;
        }

        view.logical_w = w;
        view.logical_h = h;
        view.configured = true;
        if let (Ok(wi), Ok(hi)) = (i32::try_from(w), i32::try_from(h)) {
            view.viewport.set_destination(wi, hi);
        }
        if let Some(app_idx) = view.app_idx {
            let scale = ((f64::from(view.rect.width()) / f64::from(w)).round() as i32).max(1);
            view.scale = scale;
            self.apps[app_idx].app.state.scale = scale;
        }
        view.dirty = true;
    }
}

impl SeatHandler for WaylandState {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        match capability {
            Capability::Pointer => {
                if self.pointers.iter().any(|p| p.seat == seat) {
                    return;
                }
                if let Ok(pointer) = self.seat_state.get_pointer(qh, &seat) {
                    let cursor_dev = self
                        .cursor_shape
                        .as_ref()
                        .map(|mgr| mgr.get_shape_device(&pointer, qh));
                    self.pointers.push(SeatPointer {
                        seat,
                        pointer,
                        cursor_dev,
                        pointer_view: None,
                        last_view: None,
                        px: 0.0,
                        py: 0.0,
                        press_app: None,
                    });
                }
            }
            Capability::Keyboard => {
                if self.keyboards.iter().any(|k| k.seat == seat) {
                    return;
                }
                let keyboard = seat.get_keyboard(qh, KeyboardUserData);
                self.keyboards.push(SeatKeyboard {
                    seat,
                    keyboard,
                    keymap: Keymap::new(),
                    focused_view: None,
                    last_view: None,
                });
            }
            _ => {}
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        let prev_active = self.seat_active_view(&seat);
        match capability {
            Capability::Pointer => {
                if let Some(pos) = self.pointers.iter().position(|p| p.seat == seat) {
                    let p = self.pointers.remove(pos);
                    if let Some(app_idx) = p.press_app
                        && let Some(slot) = self.apps.get_mut(app_idx)
                    {
                        slot.release_if_owned(&p.pointer);
                    }
                    if let Some(dev) = p.cursor_dev {
                        dev.destroy();
                    }
                    if p.pointer.version() >= 3 {
                        p.pointer.release();
                    }
                }
            }
            Capability::Keyboard => {
                if let Some(pos) = self.keyboards.iter().position(|k| k.seat == seat) {
                    let k = self.keyboards.remove(pos);
                    if k.keyboard.version() >= 3 {
                        k.keyboard.release();
                    }
                }
            }
            _ => {}
        }
        let next_active = self.seat_active_view(&seat);
        if prev_active != next_active {
            self.mark_view_dirty(prev_active);
            self.mark_view_dirty(next_active);
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, seat: wl_seat::WlSeat) {
        let prev_active = self.seat_active_view(&seat);
        let mut released = Vec::new();
        self.pointers.retain(|p| {
            if p.seat == seat {
                if let Some(app_idx) = p.press_app {
                    released.push((app_idx, p.pointer.clone()));
                }
                if let Some(dev) = &p.cursor_dev {
                    dev.destroy();
                }
                if p.pointer.version() >= 3 {
                    p.pointer.release();
                }
                false
            } else {
                true
            }
        });
        for (app_idx, pointer) in released {
            if let Some(slot) = self.apps.get_mut(app_idx) {
                slot.release_if_owned(&pointer);
            }
        }
        self.keyboards.retain(|k| {
            if k.seat == seat {
                if k.keyboard.version() >= 3 {
                    k.keyboard.release();
                }
                false
            } else {
                true
            }
        });
        self.mark_view_dirty(prev_active);
    }
}

impl PointerHandler for WaylandState {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        pointer: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let Some(ptr_idx) = self.pointers.iter().position(|p| &p.pointer == pointer) else {
            return;
        };
        for event in events {
            match event.kind {
                PointerEventKind::Enter { serial } => {
                    let seat = self.pointers[ptr_idx].seat.clone();
                    let prev_active = self.seat_active_view(&seat);
                    let view_idx = self.view_index_for_surface(&event.surface);
                    self.pointers[ptr_idx].pointer_view = view_idx;
                    if view_idx.is_some() {
                        self.pointers[ptr_idx].last_view = view_idx;
                    }
                    let next_active = self.seat_active_view(&seat);
                    if prev_active != next_active {
                        self.mark_view_dirty(prev_active);
                        self.mark_view_dirty(next_active);
                    }
                    if let Some(dev) = &self.pointers[ptr_idx].cursor_dev {
                        dev.set_shape(serial, Shape::Crosshair);
                    }
                    self.handle_motion(ptr_idx, event.position.0, event.position.1);
                }
                PointerEventKind::Leave { .. } => {
                    if self.view_index_for_surface(&event.surface)
                        == self.pointers[ptr_idx].pointer_view
                    {
                        self.pointers[ptr_idx].pointer_view = None;
                    }
                }
                PointerEventKind::Motion { .. } => {
                    self.handle_motion(ptr_idx, event.position.0, event.position.1);
                }
                PointerEventKind::Press { button, .. } => {
                    if button != BTN_LEFT {
                        continue;
                    }
                    let Some(idx) = self.pointers[ptr_idx].pointer_view else {
                        continue;
                    };
                    let px = self.pointers[ptr_idx].px;
                    let py = self.pointers[ptr_idx].py;
                    let has_bar = self.has_bar(idx);
                    if self.views[idx].on_bar(px, py, has_bar) {
                        continue;
                    }
                    let Some(app_idx) = self.views[idx].app_idx else {
                        continue;
                    };
                    let pt = self.views[idx].app_point(px, py);
                    if self.apps[app_idx].try_press(pointer, pt) {
                        self.pointers[ptr_idx].press_app = Some(app_idx);
                        self.redraw_app(app_idx);
                    }
                }
                PointerEventKind::Release { button, .. } => {
                    if button == BTN_LEFT
                        && let Some(app_idx) = self.pointers[ptr_idx].press_app.take()
                    {
                        self.apps[app_idx].release_if_owned(pointer);
                    }
                }
                PointerEventKind::Axis { .. } => {}
            }
        }
    }
}

impl WaylandState {
    fn handle_motion(&mut self, ptr_idx: usize, x: f64, y: f64) {
        self.pointers[ptr_idx].px = x;
        self.pointers[ptr_idx].py = y;
        let Some(view_idx) = self.pointers[ptr_idx].pointer_view else {
            return;
        };
        let Some(app_idx) = self.views[view_idx].app_idx else {
            return;
        };
        if self.pointers[ptr_idx].press_app == Some(app_idx) {
            let pt = self.views[view_idx].app_point(x, y);
            let owner = self.pointers[ptr_idx].pointer.clone();
            if self.apps[app_idx].drag_if_owned(&owner, pt) {
                self.redraw_app(app_idx);
            }
        }
    }
}

impl ShmHandler for WaylandState {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for WaylandState {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(WaylandState);
delegate_dispatch2!(WaylandState);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shm_pool_len_enforces_i32_limit() {
        assert_eq!(
            checked_shm_pool_len(1920 * 4, 1080).unwrap(),
            1920 * 4 * 1080
        );
        assert!(checked_shm_pool_len(0, 100).is_err());
        assert!(checked_shm_pool_len(usize::try_from(i32::MAX).unwrap(), 2).is_err());
    }

    #[test]
    fn overlay_pool_len_accounts_for_slot_alignment_and_i32_limit() {
        // 16383x8193 is not 64-byte aligned per frame; reserving two aligned slots avoids
        // SlotPool doubling past i32::MAX on the second buffer allocation.
        let pool = checked_overlay_pool_len(16383, 8193).unwrap();
        assert_eq!(pool % (SLOT_ALIGN * 2), 0);
        assert!(i32::try_from(pool).is_ok());
        assert!(pool >= 16383 * 8193 * 4 * 2);

        // Two frames exceeding i32::MAX (even just across the boundary after alignment) fail.
        assert!(checked_overlay_pool_len(16383, 16385).is_err());
        assert!(checked_overlay_pool_len(16384, 16384).is_err());
        assert!(checked_overlay_pool_len(0, 100).is_err());
        assert!(checked_overlay_pool_len(-1, 100).is_err());
    }

    #[test]
    fn managed_app_prevents_second_pointer_from_stealing_or_ending_drag() {
        let img = RgbaImage::new(100, 100).unwrap();
        let mut slot = ManagedApp::new(App::new(img, Vec::new()));

        // Pointer 1 starts a drag.
        assert!(slot.try_press(&1u32, Point::new(10, 10)));
        assert!(slot.drag_if_owned(&1u32, Point::new(40, 40)));
        assert_eq!(slot.app.state.selection, Rect::new(10, 10, 41, 41));

        // Pointer 2 cannot overwrite the drag, move it, or release it.
        assert!(!slot.try_press(&2u32, Point::new(80, 80)));
        assert!(!slot.drag_if_owned(&2u32, Point::new(90, 90)));
        slot.release_if_owned(&2u32);
        assert_eq!(slot.app.state.selection, Rect::new(10, 10, 41, 41));

        // Pointer 1 still owns and can continue dragging, then release.
        assert!(slot.drag_if_owned(&1u32, Point::new(50, 60)));
        assert_eq!(slot.app.state.selection, Rect::new(10, 10, 51, 61));
        slot.release_if_owned(&1u32);

        // Once released, pointer 2 can start a new drag.
        assert!(slot.try_press(&2u32, Point::new(70, 70)));
        assert!(slot.drag_if_owned(&2u32, Point::new(80, 80)));
        assert_eq!(slot.app.state.selection, Rect::new(70, 70, 81, 81));
    }

    #[test]
    fn seat_target_prefers_seat_pointer_then_keyboard_focus() {
        // Active hovered pointer wins over keyboard focus.
        assert_eq!(
            resolve_seat_target(Some(0), Some(1), Some(2), Some(3)),
            Some(0)
        );
        // Last pointer view wins after pointer leave over keyboard focus.
        assert_eq!(
            resolve_seat_target(None, Some(1), Some(2), Some(3)),
            Some(1)
        );
        // Before any pointer event on this seat, keyboard focus is used.
        assert_eq!(resolve_seat_target(None, None, Some(2), Some(3)), Some(2));
        // Last keyboard view is retained if keyboard leaves without a pointer.
        assert_eq!(resolve_seat_target(None, None, None, Some(3)), Some(3));
        assert_eq!(resolve_seat_target(None, None, None, None), None);
    }
}
