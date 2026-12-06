use std::process::ExitCode;

use vshot::cli::{ResolvedBackend, parse_args, resolve_backend};

fn main() -> ExitCode {
    env_logger::init();
    let cli = parse_args();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let backend = resolve_backend(cli.backend, wayland_display.as_deref());

    let result = match backend {
        ResolvedBackend::Wayland => vshot::wayland::run(cli.all),
        ResolvedBackend::X11 => vshot::x11::run(cli.all),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("vshot: {err:#}");
            ExitCode::FAILURE
        }
    }
}
