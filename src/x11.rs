//! Pure-Rust X11 backend via `x11rb` for dwm and other X11 window managers.

pub mod capture;
pub mod render;
pub mod session;

use anyhow::{Context, Result, anyhow};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;

use crate::image::Point;
use crate::ui::App;

use self::capture::capture;
use self::render::Renderer;
use self::session::Session;

/// Clipboard command used on X11.
pub const CLIPBOARD_CMD: &[&str] = &["xclip", "-selection", "clipboard", "-t", "image/png"];

/// Runs `vshot` on the X server named by `$DISPLAY`.
///
/// # Errors
///
/// Returns an error if connecting to the X server, capturing the screen, mapping/grabbing
/// the overlay window, or communicating with the X server fails.
pub fn run(all: bool) -> Result<()> {
    let (conn, screen_num) = RustConnection::connect(None).context("connect to X server")?;

    // Capture before creating/mapping any overlay window so it never appears in the shot.
    let (img, bounds) = match capture(&conn, screen_num, all) {
        Ok(result) => result,
        Err(err) => {
            if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty()) {
                return Err(anyhow!(
                    "capture: {err:#} (XWayland can't read the screen; use --backend wayland)"
                ));
            }
            return Err(err.context("capture"));
        }
    };

    let session = Session::new(conn, screen_num, bounds)?;
    let clipboard: Vec<String> = CLIPBOARD_CMD.iter().map(|s| (*s).to_string()).collect();
    let mut app = App::new(img, clipboard);

    let renderer = Renderer::new(&session, &app.image)?;
    renderer.draw(&session, &app.state)?;
    session.map()?;

    while !app.done() {
        let first = session
            .conn
            .wait_for_event()
            .context("connection to the X server closed")?;

        // Drain all queued events before redrawing once so fast pointer motion
        // never backs up behind redraws.
        let mut dirty = handle_event(&session, &renderer, &mut app, first)?;
        while !app.done() {
            match session.conn.poll_for_event().context("poll X11 event")? {
                Some(ev) => {
                    if handle_event(&session, &renderer, &mut app, ev)? {
                        dirty = true;
                    }
                }
                None => break,
            }
        }
        if dirty && !app.done() {
            renderer.draw(&session, &app.state)?;
        }
    }

    Ok(())
}

fn handle_event(
    session: &Session,
    renderer: &Renderer,
    app: &mut App,
    event: Event,
) -> Result<bool> {
    match event {
        Event::Expose(e) => {
            if e.count == 0 {
                renderer.present(session)?;
            }
        }
        Event::ButtonPress(e) => {
            if e.detail == 1 && i32::from(e.event_y) < renderer.bar_y {
                return Ok(app.press(Point::new(i32::from(e.event_x), i32::from(e.event_y))));
            }
        }
        Event::MotionNotify(e) => {
            return Ok(app.drag(Point::new(i32::from(e.event_x), i32::from(e.event_y))));
        }
        Event::ButtonRelease(e) => {
            if e.detail == 1 {
                app.release();
            }
        }
        Event::KeyPress(e) => {
            let sym = session.keysym(e.detail, e.state);
            app.key(sym);
            return Ok(true);
        }
        Event::Error(e) => {
            log::error!("X11 protocol error: {e:?}");
        }
        _ => {}
    }
    Ok(false)
}
