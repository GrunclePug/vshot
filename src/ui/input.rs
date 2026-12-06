use super::{App, KEY_BACKSPACE, KEY_ESCAPE, KEY_KP_ENTER, KEY_RETURN, Keysym};

impl App {
    /// Handles a key press translated to an X11/XKB keysym by the display backend.
    pub fn key(&mut self, sym: Keysym) {
        if self.state.command {
            self.command_key(sym);
            return;
        }

        match sym {
            KEY_ESCAPE => {
                if self.state.has_selection() {
                    self.state.clear_selection();
                    self.state.message.clear();
                } else {
                    self.quit = true;
                }
            }
            sym if sym == u32::from(b':') => {
                self.state.command = true;
                self.state.command_buf.clear();
                self.state.message.clear();
            }
            sym if sym == u32::from(b'y') => {
                self.yank();
            }
            _ => {}
        }
    }

    fn command_key(&mut self, sym: Keysym) {
        match sym {
            KEY_ESCAPE => {
                self.state.command = false;
            }
            KEY_RETURN | KEY_KP_ENTER => {
                self.state.command = false;
                let line = self.state.command_buf.clone();
                self.execute(&line);
            }
            KEY_BACKSPACE => {
                if self.state.command_buf.is_empty() {
                    self.state.command = false;
                } else {
                    self.state.command_buf.pop();
                }
            }
            0x20..=0x7e => {
                if let Some(ch) = char::from_u32(sym) {
                    self.state.command_buf.push(ch);
                }
            }
            _ => {}
        }
    }

    /// Executes an ex-style command line:
    /// - `:w [file]`       save the selection (or whole capture)
    /// - `:wq [file]`, `:x` save, then quit if saving succeeded
    /// - `:q`, `:q!`       quit
    pub(crate) fn execute(&mut self, line: &str) {
        let (cmd, arg) = parse_command(line);
        match cmd {
            "" => {}
            "q" | "q!" => {
                self.quit = true;
            }
            "w" | "wq" | "x" => match self.save(arg) {
                Ok(path) => {
                    self.state.message = format!("Saved {}", path.display());
                    self.quit = cmd != "w";
                }
                Err(err) => {
                    self.state.message = format!("Error: {err:#}");
                }
            },
            _ => {
                self.state.message = format!("Not an editor command: {cmd}");
            }
        }
    }
}

/// Splits an ex-style command line into its command word and trailing argument,
/// preserving internal spaces in file names.
pub fn parse_command(line: &str) -> (&str, &str) {
    let trimmed = line.trim();
    match trimmed.split_once(' ') {
        Some((cmd, arg)) => (cmd, arg.trim()),
        None => (trimmed, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::{Rect, RgbaImage};
    use tempfile::tempdir;

    fn test_app() -> App {
        let img = RgbaImage::new(32, 32).unwrap();
        App::new(img, vec!["true".to_string()])
    }

    #[test]
    fn parses_vim_commands() {
        let cases = [
            ("w", "w", ""),
            ("  wq  out.png ", "wq", "out.png"),
            ("w my shot.png", "w", "my shot.png"),
            ("wat", "wat", ""),
            ("", "", ""),
            ("x /tmp/foo.png", "x", "/tmp/foo.png"),
            ("q!", "q!", ""),
        ];
        for (line, want_cmd, want_arg) in cases {
            let (cmd, arg) = parse_command(line);
            assert_eq!((cmd, arg), (want_cmd, want_arg), "line={line:?}");
        }
    }

    #[test]
    fn unknown_command_does_not_save_or_quit() {
        let mut app = test_app();
        app.execute("wat");
        assert!(!app.done());
        assert_eq!(app.state.message, "Not an editor command: wat");
    }

    #[test]
    fn escape_clears_selection_before_quitting() {
        let mut app = test_app();
        app.state.selection = Rect::new(4, 4, 16, 16);
        app.state.message = "hi".to_string();

        app.key(KEY_ESCAPE);
        assert!(!app.done());
        assert!(!app.state.has_selection());
        assert!(app.state.message.is_empty());

        app.key(KEY_ESCAPE);
        assert!(app.done());
    }

    #[test]
    fn command_mode_editing_and_backspace_exit() {
        let mut app = test_app();
        app.key(u32::from(b':'));
        assert!(app.state.command);
        app.key(u32::from(b'w'));
        app.key(u32::from(b'q'));
        assert_eq!(app.state.command_buf, "wq");
        app.key(KEY_BACKSPACE);
        assert_eq!(app.state.command_buf, "w");
        app.key(KEY_BACKSPACE);
        assert!(app.state.command);
        app.key(KEY_BACKSPACE);
        assert!(!app.state.command);
    }

    #[test]
    fn command_w_saves_without_quitting_and_wq_quits() {
        let dir = tempdir().unwrap();
        let p1 = dir.path().join("first.png");
        let p2 = dir.path().join("second.png");
        let p3 = dir.path().join("third.png");

        let mut app = test_app();
        app.execute(&format!("w {}", p1.display()));
        assert!(!app.done());
        assert!(p1.exists());
        assert_eq!(app.state.message, format!("Saved {}", p1.display()));

        app.execute(&format!("wq {}", p2.display()));
        assert!(app.done());
        assert!(p2.exists());

        let mut app2 = test_app();
        app2.execute(&format!("x {}", p3.display()));
        assert!(app2.done());
        assert!(p3.exists());
    }

    #[test]
    fn command_wq_does_not_quit_when_save_fails() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("nonexistent-dir").join("shot.png");

        let mut app = test_app();
        app.execute(&format!("wq {}", missing.display()));
        assert!(!app.done());
        assert!(app.state.message.starts_with("Error: "));
    }

    #[test]
    fn yank_quits_on_success_and_stays_open_on_failure() {
        let mut ok_app = test_app();
        ok_app.key(u32::from(b'y'));
        assert!(ok_app.done());

        let mut fail_app = App::new(RgbaImage::new(8, 8).unwrap(), vec!["false".to_string()]);
        fail_app.key(u32::from(b'y'));
        assert!(!fail_app.done());
        assert!(fail_app.state.message.starts_with("Error: "));
    }
}
