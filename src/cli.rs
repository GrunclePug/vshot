//! Command-line flag parsing with backwards compatibility for legacy single-dash Go flags.

use std::ffi::OsString;

use clap::{ArgAction, Parser, ValueEnum};

/// Display server backend selection.
#[derive(Copy, Clone, Debug, Eq, PartialEq, ValueEnum)]
pub enum Backend {
    /// Detect Wayland when `WAYLAND_DISPLAY` is non-empty, otherwise use X11.
    Auto,
    /// Force the Wayland backend.
    Wayland,
    /// Force the X11 backend.
    X11,
}

/// Concrete backend after auto-detection.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ResolvedBackend {
    /// Wayland (`wlr-screencopy` + `wlr-layer-shell`).
    Wayland,
    /// X11 (`x11rb`).
    X11,
}

/// Screen selection and capture tool for Wayland and X11.
#[derive(Clone, Debug, Eq, PartialEq, Parser)]
#[command(
    name = "vshot",
    version,
    about = "A screen selection and capture tool for Wayland and X11"
)]
pub struct Cli {
    /// Capture all monitors as one image instead of the monitor under the pointer.
    #[arg(
        long,
        default_value_t = false,
        default_missing_value = "true",
        num_args = 0..=1,
        require_equals = true,
        action = ArgAction::Set,
        overrides_with = "all"
    )]
    pub all: bool,

    /// Display backend to use: auto, x11, or wayland.
    #[arg(long, value_enum, default_value_t = Backend::Auto)]
    pub backend: Backend,
}

/// Normalizes legacy Go single-dash flags (`-all`, `-all=bool`, `-backend`, `-v`, `--v`)
/// into standard clap flags.
///
/// Stops normalizing after a `--` end-of-options sentinel, and leaves the value argument
/// following `-backend` / `--backend` untouched.
pub fn normalize_legacy_args<I, T>(args: I) -> Vec<OsString>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut out = Vec::new();
    let mut iter = args.into_iter().map(Into::into);
    let mut after_double_dash = false;
    let mut expect_backend_val = false;

    if let Some(program) = iter.next() {
        out.push(program);
    }

    for arg in iter {
        if after_double_dash {
            out.push(arg);
            continue;
        }
        if expect_backend_val {
            expect_backend_val = false;
            out.push(arg);
            continue;
        }
        if let Some(s) = arg.to_str() {
            if s == "--" {
                after_double_dash = true;
                out.push(arg);
                continue;
            }
            if s == "-all" {
                out.push(OsString::from("--all"));
                continue;
            }
            if let Some(val) = s.strip_prefix("-all=") {
                out.push(OsString::from(format!("--all={val}")));
                continue;
            }
            if s == "-backend" {
                expect_backend_val = true;
                out.push(OsString::from("--backend"));
                continue;
            }
            if let Some(val) = s.strip_prefix("-backend=") {
                out.push(OsString::from(format!("--backend={val}")));
                continue;
            }
            if s == "-v" || s == "--v" {
                out.push(OsString::from("-V"));
                continue;
            }
            if s == "--backend" {
                expect_backend_val = true;
                out.push(arg);
                continue;
            }
        }
        out.push(arg);
    }

    out
}

/// Parses command-line arguments from the current process environment.
pub fn parse_args() -> Cli {
    let normalized = normalize_legacy_args(std::env::args_os());
    Cli::parse_from(normalized)
}

/// Parses command-line arguments from an arbitrary iterator (for testing).
///
/// # Errors
///
/// Returns a [`clap::Error`] if parsing fails or `--help` / `--version` is requested.
pub fn parse_args_from<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let normalized = normalize_legacy_args(args);
    Cli::try_parse_from(normalized)
}

/// Resolves [`Backend::Auto`] using the `WAYLAND_DISPLAY` environment value.
pub fn resolve_backend(backend: Backend, wayland_display: Option<&str>) -> ResolvedBackend {
    match backend {
        Backend::Wayland => ResolvedBackend::Wayland,
        Backend::X11 => ResolvedBackend::X11,
        Backend::Auto => {
            if wayland_display.is_some_and(|v| !v.is_empty()) {
                ResolvedBackend::Wayland
            } else {
                ResolvedBackend::X11
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;

    #[test]
    fn parses_modern_and_legacy_flags() {
        let cases: &[(&[&str], bool, Backend)] = &[
            (&["vshot"], false, Backend::Auto),
            (&["vshot", "--all"], true, Backend::Auto),
            (&["vshot", "--all=true"], true, Backend::Auto),
            (&["vshot", "--all=false"], false, Backend::Auto),
            (&["vshot", "-all"], true, Backend::Auto),
            (&["vshot", "-all=true"], true, Backend::Auto),
            (&["vshot", "-all=false"], false, Backend::Auto),
            (&["vshot", "-all", "-all"], true, Backend::Auto),
            (&["vshot", "--all", "-all=false"], false, Backend::Auto),
            (&["vshot", "--backend", "x11"], false, Backend::X11),
            (&["vshot", "--backend=wayland"], false, Backend::Wayland),
            (&["vshot", "-backend", "x11"], false, Backend::X11),
            (&["vshot", "-backend=wayland"], false, Backend::Wayland),
            (&["vshot", "-all", "-backend", "auto"], true, Backend::Auto),
            (&["vshot", "-backend", "x11", "-all"], true, Backend::X11),
        ];

        for &(argv, want_all, want_backend) in cases {
            let cli = parse_args_from(argv).unwrap_or_else(|e| panic!("failed {argv:?}: {e}"));
            assert_eq!(cli.all, want_all, "argv={argv:?}");
            assert_eq!(cli.backend, want_backend, "argv={argv:?}");
        }
    }

    #[test]
    fn legacy_and_modern_version_flags_work() {
        for flag in ["-v", "--v", "-V", "--version"] {
            let err = parse_args_from(["vshot", flag]).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::DisplayVersion, "flag={flag}");
            let rendered = err.to_string();
            assert!(
                rendered.contains("vshot") && rendered.contains(env!("CARGO_PKG_VERSION")),
                "unexpected version text for {flag}: {rendered}"
            );
        }
    }

    #[test]
    fn rejects_invalid_backend_and_positional_args() {
        let err = parse_args_from(["vshot", "-backend", "bogus"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidValue);

        let err = parse_args_from(["vshot", "extra"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);

        let err = parse_args_from(["vshot", "--all", "extra"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);

        // Ensure `--` stops legacy normalization so `-all` after `--` is rejected as positional.
        let err = parse_args_from(["vshot", "--", "-all"]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnknownArgument);
    }

    #[test]
    fn resolves_backend_auto_wayland_first() {
        assert_eq!(
            resolve_backend(Backend::Auto, Some("wayland-0")),
            ResolvedBackend::Wayland
        );
        assert_eq!(
            resolve_backend(Backend::Auto, Some("")),
            ResolvedBackend::X11
        );
        assert_eq!(resolve_backend(Backend::Auto, None), ResolvedBackend::X11);
        assert_eq!(
            resolve_backend(Backend::X11, Some("wayland-0")),
            ResolvedBackend::X11
        );
        assert_eq!(
            resolve_backend(Backend::Wayland, None),
            ResolvedBackend::Wayland
        );
    }
}
