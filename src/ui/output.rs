use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use jiff::ZonedDateTime;

use crate::config::{DEFAULT_DIR, TIMESTAMP_FORMAT};
use crate::image::{Rect, RgbaImage, encode_png, write_png_file};

use super::App;

impl App {
    /// Saves the active selection (or entire capture) as PNG and returns the path written.
    pub(crate) fn save(&self, arg: &str) -> Result<PathBuf> {
        let home = user_home_dir();
        let now_name = timestamp_filename(&ZonedDateTime::now());
        let path = resolve_path(arg, &now_name, home.as_deref())?;

        // Create the default directory on first use; other paths must already exist.
        if let Ok(default_dir) = expand_home(DEFAULT_DIR, home.as_deref()) {
            let clean_default = clean_path(&default_dir);
            if path.parent() == Some(clean_default.as_path()) {
                fs::create_dir_all(&clean_default)
                    .with_context(|| format!("create directory {}", clean_default.display()))?;
            }
        }

        write_png_file(&path, &self.image, self.target_rect())?;
        Ok(path)
    }

    /// Copies the active selection (or entire capture) to the clipboard and exits on success.
    pub(crate) fn yank(&mut self) {
        if let Err(err) = copy_to_clipboard(&self.clipboard, &self.image, self.target_rect()) {
            self.state.message = format!("Error: {err:#}");
            return;
        }
        self.quit = true;
    }
}

fn timestamp_filename(now: &ZonedDateTime) -> String {
    now.strftime(TIMESTAMP_FORMAT).to_string()
}

fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Maps a `:w` argument to a destination file path.
///
/// An empty argument yields `timestamp_name` inside [`DEFAULT_DIR`]; relative paths
/// are resolved relative to [`DEFAULT_DIR`]; `~` and `~/` expand via `home`;
/// absolute paths are normalized cleanly.
///
/// # Errors
///
/// Returns an error if `~` expansion is needed and `home` is `None`.
pub fn resolve_path(arg: &str, timestamp_name: &str, home: Option<&Path>) -> Result<PathBuf> {
    if arg == "~" || arg.starts_with("~/") {
        return expand_home(arg, home).map(|p| clean_path(&p));
    }
    if Path::new(arg).is_absolute() {
        return Ok(clean_path(Path::new(arg)));
    }
    let dir = expand_home(DEFAULT_DIR, home)?;
    let name = if arg.is_empty() { timestamp_name } else { arg };
    Ok(clean_path(&dir.join(name)))
}

/// Expands a leading `~` or `~/` path using `home`.
///
/// # Errors
///
/// Returns an error if `p` starts with `~` or `~/` and `home` is `None`.
pub fn expand_home(p: &str, home: Option<&Path>) -> Result<PathBuf> {
    if p == "~" {
        return home
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow!("HOME is not set"));
    }
    if let Some(rest) = p.strip_prefix("~/") {
        let base = home.ok_or_else(|| anyhow!("HOME is not set"))?;
        // Strip repeated leading slashes so `~//tmp/shot.png` joins under `$HOME`
        // rather than replacing `base` with an absolute path.
        let rest = rest.trim_start_matches('/');
        return Ok(base.join(rest));
    }
    Ok(PathBuf::from(p))
}

/// Lexically normalizes `.` and `..` path components without touching the filesystem.
pub fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let is_abs = path.is_absolute();
    let mut parts: Vec<std::ffi::OsString> = Vec::new();

    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(last) = parts.last()
                    && last != ".."
                {
                    parts.pop();
                } else if !is_abs {
                    parts.push(std::ffi::OsString::from(".."));
                }
            }
            Component::Normal(s) => parts.push(s.to_os_string()),
        }
    }

    for part in parts {
        out.push(part);
    }
    if out.as_os_str().is_empty() {
        out.push(".");
    }
    out
}

fn copy_to_clipboard(argv: &[String], img: &RgbaImage, crop: Rect) -> Result<()> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| anyhow!("clipboard command is not configured"))?;

    let mut png_bytes = Vec::new();
    encode_png(img, crop, &mut png_bytes)?;

    // xclip and wl-copy take ownership of the clipboard, then fork a background
    // child that keeps serving it after vshot exits. Leaving stdout/stderr as
    // pipes would block waiting for that child to close them.
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| program.to_string())?;

    let write_res = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&png_bytes)
    } else {
        Ok(())
    };

    // Always reap the child even if writing to stdin failed (e.g. BrokenPipe when the
    // clipboard helper exited immediately without draining stdin).
    let status = child
        .wait()
        .with_context(|| format!("wait for {program}"))?;
    if !status.success() {
        bail!("{program}: exited with {status}");
    }
    if let Err(err) = write_res
        && err.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(err).with_context(|| format!("write PNG to {program}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use jiff::tz::TimeZone;

    #[test]
    fn formats_timestamp_like_go_layout() {
        let dt = date(2026, 10, 3).at(14, 5, 9, 0);
        let zoned = dt.to_zoned_datetime(TimeZone::UTC).unwrap();
        assert_eq!(
            timestamp_filename(&zoned),
            "Screenshot_2026-10-03_140509.png"
        );
    }

    #[test]
    fn resolves_paths_consistently() {
        let home = Path::new("/home/alice");
        let default_dir = PathBuf::from("/home/alice/Pictures/Screenshots");
        let ts = "Screenshot_2026-10-03_140509.png";

        let cases = [
            ("", default_dir.join(ts)),
            ("shot.png", default_dir.join("shot.png")),
            ("~/shot.png", PathBuf::from("/home/alice/shot.png")),
            ("~//tmp/shot.png", PathBuf::from("/home/alice/tmp/shot.png")),
            ("~///", PathBuf::from("/home/alice")),
            ("/tmp/shot.png", PathBuf::from("/tmp/shot.png")),
            ("/tmp//a/../shot.png", PathBuf::from("/tmp/shot.png")),
            ("~other/shot.png", default_dir.join("~other/shot.png")),
        ];

        for (arg, want) in cases {
            let got = resolve_path(arg, ts, Some(home)).unwrap();
            assert_eq!(got, want, "arg={arg:?}");
        }
    }

    #[test]
    fn expand_home_errors_without_home() {
        assert!(expand_home("~/shot.png", None).is_err());
        assert!(expand_home("~", None).is_err());
        assert_eq!(
            expand_home("/tmp/shot.png", None).unwrap(),
            PathBuf::from("/tmp/shot.png")
        );
    }

    #[test]
    fn copy_to_clipboard_does_not_hang_when_child_forks_background_server() {
        // Simulate wl-copy / xclip behavior: read stdin, fork a child that stays alive
        // briefly with inherited stdout/stderr, and exit immediately in the parent.
        let img = RgbaImage::new(4, 4).unwrap();
        let argv = vec![
            "sh".to_string(),
            "-c".to_string(),
            "cat >/dev/null; (sleep 1) &".to_string(),
        ];
        let start = std::time::Instant::now();
        copy_to_clipboard(&argv, &img, img.bounds()).unwrap();
        assert!(
            start.elapsed() < std::time::Duration::from_millis(500),
            "clipboard command blocked on background child"
        );
    }

    #[test]
    fn copy_to_clipboard_reaps_child_and_reports_exit_status_on_broken_pipe() {
        // Build an incompressible >128 KiB image so PNG bytes exceed the 64 KiB pipe buffer.
        let mut pixels = vec![0u8; 256 * 256 * 4];
        let mut x: u32 = 0x1234_5678;
        for b in &mut pixels {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        let img = RgbaImage::from_raw(256, 256, pixels).unwrap();
        let argv = vec!["sh".to_string(), "-c".to_string(), "exit 7".to_string()];
        let err = copy_to_clipboard(&argv, &img, img.bounds()).unwrap_err();
        assert!(
            err.to_string().contains("exited with"),
            "expected exit status error instead of broken pipe: {err:#}"
        );
    }
}
