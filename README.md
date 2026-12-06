# vshot

A screen selection and capture tool for Wayland and X11.

## Overview

`vshot` freezes the screen, lets you select, move, and resize a region with the mouse, and saves PNG images or copies them to the clipboard with vim-style keys. It targets tiling window manager setups on both wlroots-based Wayland compositors (river, sway, Hyprland) and X11 (dwm, i3, bspwm), speaking each display protocol directly without a GUI toolkit. It builds as a single pure-Rust binary with no C or C++ build dependencies.

## Features

* **Interactive region selection**: Click and drag to select a region, drag any of the eight grab handles to resize, drag inside to move, or click outside to clear.
* **Vim-style commands**: Copy to the clipboard with `y`, clear or exit with `Esc`, save with `:w [file]`, save and exit with `:wq [file]` or `:x`, and quit with `:q`.
* **Automatic backend detection**: Uses Wayland when `WAYLAND_DISPLAY` is set and falls back to X11 otherwise, with `--backend` to override.
* **Multi-monitor and HiDPI support**: Shows an overlay on every Wayland output with logical-pixel scaling, and supports spanning selections across monitors with `--all`.
* **Per-backend themes**: Ships distinct color schemes for Wayland and X11 overlays in `src/config.rs`.
* **Pure Rust**: Written with `unsafe_code = "forbid"` using `wayland-client`, `smithay-client-toolkit`, `kbvm`, and `x11rb` with zero C/C++ compile dependencies or `pkg-config` requirements.

## Installation

### Requirements

* Rust 1.100+ and Make
* Wayland compositor with `wlr-screencopy`, `wlr-layer-shell`, and `wp-viewporter` (GNOME and KDE are not supported), or a 24-/32-bit TrueColor X11 display
* Clipboard helper at runtime: `wl-copy` (`wl-clipboard`) on Wayland, `xclip` on X11

### Build

```bash
git clone https://github.com/GrunclePug/vshot.git
cd vshot
make build
sudo make install    # installs to /usr/local/bin
```

`sudo make uninstall` removes the installed binary.

## Usage

```bash
vshot                      # capture the monitor under the pointer
vshot --all                # capture all monitors as one image
vshot --backend wayland    # force Wayland or x11 (default: auto)
vshot --version            # print version
```

Legacy single-dash flags (`-all`, `-backend`, `-v`) are also accepted for backwards compatibility with existing window manager configs.

On Wayland, every monitor displays the frozen overlay. Keys act on the monitor under the pointer, which shows the status bar. With `--all`, every monitor shows the status bar and selections can span monitors (requires `xdg-output` support and matching output scales). Rotated or flipped outputs are not supported yet.

### Controls

| Input | Action |
| --- | --- |
| Click and drag | Select a region |
| Drag a handle | Resize the selection |
| Drag inside | Move the selection |
| Click outside | Clear the selection |
| `y` | Copy the selection (or full capture) to the clipboard and exit |
| `Esc` | Clear the selection, or exit if there is none |
| `:w [file]` | Save the selection (or full capture) as PNG |
| `:wq [file]`, `:x` | Save, then exit if saving succeeded |
| `:q`, `:q!` | Exit |

Without a filename, `:w` writes a timestamped file (`Screenshot_YYYY-MM-DD_HHMMSS.png`) to `~/Pictures/Screenshots`, creating that directory on first use. Relative paths are placed inside `~/Pictures/Screenshots`; absolute paths and `~/` expand as expected.

### Configuration

| Variable | Flag | Default | Description |
| --- | --- | --- | --- |
| `WAYLAND_DISPLAY` | `--backend` / `-backend` | `auto` | Display backend (`auto`, `wayland`, `x11`); auto selects Wayland when `WAYLAND_DISPLAY` is set |
| — | `--all` / `-all` | `false` | Capture all monitors as a single spanning image |
| `RUST_LOG` | — | `error` | Log filter for stderr diagnostics (`error`, `warn`, `info`, `debug`) |

Compile-time defaults and themes live in `src/config.rs` (edit and rebuild to customize):

* `DOT_SIZE = 4`: Grab handle radius in logical pixels.
* `DEFAULT_DIR = "~/Pictures/Screenshots"`: Default output directory for `:w`.
* `TIMESTAMP_FORMAT = "Screenshot_%Y-%m-%d_%H%M%S.png"`: Timestamp filename format for `:w` with no argument.
* `WAYLAND_THEME`: Border `#5FD4C4` (2px), bar `#0E141A`, text `#E6EDF0`, mask `#0E141A` (50%).
* `X11_THEME`: Border `#FF00FF` (1px), bar `#222222`, text `#BBBBBB`, mask `#000000` (50%).

## Development

* `make run ARGS="--all"` — run a debug build
* `make test` — run unit, doc, and headless Wayland integration tests (Wayland tests run in an isolated headless `river` + `swm` session with `grim`, failing if any of them is missing unless `VSHOT_ALLOW_SKIP_HEADLESS=1` is set)
* `make fmt` — format with `rustfmt`
* `make fmt-check` — check formatting without changing files
* `make lint` — run `clippy` with `-D warnings`
* `make ci` — run `fmt-check`, `lint`, and `test`
* `make build` — build a stripped release binary
* `make clean` — remove build artifacts

## Contributing

Fork the repository and open a pull request.

## License

MIT. See [LICENSE](LICENSE).

## Author

Chad Humphries | [Website](https://grunclepug.com/) | [GitHub](https://github.com/GrunclePug) | [More projects](https://github.com/GrunclePug?tab=repositories)
