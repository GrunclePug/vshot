//! End-to-end headless Wayland verification inside an isolated headless `river` session.

use std::fs::{self, File};
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use tempfile::TempDir;
use vshot::config::WAYLAND_THEME;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};

const BTN_LEFT: u32 = 0x110;

/// Minimal US-style XKB keymap covering all keys exercised in headless tests.
const TEST_KEYMAP: &[u8] = br#"xkb_keymap {
    xkb_keycodes "vshot_test" {
        minimum = 8;
        maximum = 255;
        <ESC>  = 9;
        <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
        <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
        <AE11> = 20;
        <BKSP> = 22;
        <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
        <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
        <RTRN> = 36;
        <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
        <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
        <LFSH> = 50;
        <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
        <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
        <SPCE> = 65;
    };
    xkb_types "vshot_test" {
        type "TWO_LEVEL" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
        };
    };
    xkb_compatibility "vshot_test" {};
    xkb_symbols "vshot_test" {
        key <ESC>  { [ Escape ] };
        key <AE01> { [ 1, exclam ] };
        key <AE02> { [ 2, at ] };
        key <AE03> { [ 3, numbersign ] };
        key <AE04> { [ 4, dollar ] };
        key <AE05> { [ 5, percent ] };
        key <AE06> { [ 6, asciicircum ] };
        key <AE07> { [ 7, ampersand ] };
        key <AE08> { [ 8, asterisk ] };
        key <AE09> { [ 9, parenleft ] };
        key <AE10> { [ 0, parenright ] };
        key <AE11> { [ minus, underscore ] };
        key <BKSP> { [ BackSpace ] };
        key <AD01> { [ q, Q ] }; key <AD02> { [ w, W ] }; key <AD03> { [ e, E ] };
        key <AD04> { [ r, R ] }; key <AD05> { [ t, T ] }; key <AD06> { [ y, Y ] };
        key <AD07> { [ u, U ] }; key <AD08> { [ i, I ] }; key <AD09> { [ o, O ] };
        key <AD10> { [ p, P ] };
        key <RTRN> { [ Return ] };
        key <AC01> { [ a, A ] }; key <AC02> { [ s, S ] }; key <AC03> { [ d, D ] };
        key <AC04> { [ f, F ] }; key <AC05> { [ g, G ] }; key <AC06> { [ h, H ] };
        key <AC07> { [ j, J ] }; key <AC08> { [ k, K ] }; key <AC09> { [ l, L ] };
        key <AC10> { [ semicolon, colon ] };
        key <LFSH> { [ Shift_L ] };
        key <AB01> { [ z, Z ] }; key <AB02> { [ x, X ] }; key <AB03> { [ c, C ] };
        key <AB04> { [ v, V ] }; key <AB05> { [ b, B ] }; key <AB06> { [ n, N ] };
        key <AB07> { [ m, M ] }; key <AB08> { [ comma, less ] };
        key <AB09> { [ period, greater ] }; key <AB10> { [ slash, question ] };
        key <SPCE> { [ space ] };
        modifier_map Shift { <LFSH> };
    };
};
"#;

/// Maps an ASCII character to `(evdev_keycode, shifted)`.
fn ascii_to_evdev(ch: char) -> (u32, bool) {
    match ch {
        '1' => (2, false),
        '2' => (3, false),
        '3' => (4, false),
        '4' => (5, false),
        '5' => (6, false),
        '6' => (7, false),
        '7' => (8, false),
        '8' => (9, false),
        '9' => (10, false),
        '0' => (11, false),
        '-' => (12, false),
        '_' => (12, true),
        'q' => (16, false),
        'w' => (17, false),
        'e' => (18, false),
        'r' => (19, false),
        't' => (20, false),
        'y' => (21, false),
        'u' => (22, false),
        'i' => (23, false),
        'o' => (24, false),
        'p' => (25, false),
        'a' => (30, false),
        's' => (31, false),
        'd' => (32, false),
        'f' => (33, false),
        'g' => (34, false),
        'h' => (35, false),
        'j' => (36, false),
        'k' => (37, false),
        'l' => (38, false),
        ';' => (39, false),
        ':' => (39, true),
        'z' => (44, false),
        'x' => (45, false),
        'c' => (46, false),
        'v' => (47, false),
        'b' => (48, false),
        'n' => (49, false),
        'm' => (50, false),
        '.' => (52, false),
        '/' => (53, false),
        ' ' => (57, false),
        'A'..='Z' => (ascii_to_evdev(ch.to_ascii_lowercase()).0, true),
        other => panic!("unsupported test character: {other:?}"),
    }
}

struct ChildGuard(Child);

impl ChildGuard {
    fn wait_timeout(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = self.0.try_wait().expect("try_wait child") {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(25));
        }
        None
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct HeadlessRiver {
    runtime_dir: TempDir,
    socket_name: String,
    _river: ChildGuard,
}

impl HeadlessRiver {
    fn start(outputs: u32) -> Option<Self> {
        if !command_exists("river") || !command_exists("grim") {
            return None;
        }
        // Keep XDG_RUNTIME_DIR short (Unix sockets cap sun_path at 108 bytes).
        let runtime_dir = tempfile::Builder::new()
            .prefix("vs")
            .tempdir_in("/tmp")
            .expect("create private XDG_RUNTIME_DIR");

        let child = Command::new("river")
            .arg("-no-xwayland")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("XDG_RUNTIME_DIR", runtime_dir.path())
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_HEADLESS_OUTPUTS", outputs.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn headless river");
        let guard = ChildGuard(child);

        let deadline = Instant::now() + Duration::from_secs(5);
        let socket_name = loop {
            if let Some(name) = find_wayland_socket(runtime_dir.path()) {
                break name;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for headless river socket in {}",
                runtime_dir.path().display()
            );
            thread::sleep(Duration::from_millis(25));
        };

        Some(Self {
            runtime_dir,
            socket_name,
            _river: guard,
        })
    }

    fn socket_path(&self) -> PathBuf {
        self.runtime_dir.path().join(&self.socket_name)
    }

    fn grim(&self, filename: &str) -> DecodedPng {
        let out = self.runtime_dir.path().join(filename);
        let status = Command::new("grim")
            .arg(&out)
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("XDG_RUNTIME_DIR", self.runtime_dir.path())
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .status()
            .expect("run grim");
        assert!(status.success(), "grim failed with {status}");
        decode_png_file(&out)
    }

    fn spawn_vshot(&self, args: &[&str], stub_bin: &Path, clip_out: &Path) -> ChildGuard {
        let orig_path = std::env::var_os("PATH").unwrap_or_default();
        let mut new_path = std::ffi::OsString::from(stub_bin);
        new_path.push(":");
        new_path.push(orig_path);

        let child = Command::new(env!("CARGO_BIN_EXE_vshot"))
            .args(args)
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("XDG_RUNTIME_DIR", self.runtime_dir.path())
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("PATH", new_path)
            .env("VSHOT_CLIP_OUT", clip_out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn vshot");
        ChildGuard(child)
    }
}

struct StubState;

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for StubState {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for StubState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrVirtualPointerManagerV1, ()> for StubState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerManagerV1,
        _: <ZwlrVirtualPointerManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrVirtualPointerV1, ()> for StubState {
    fn event(
        _: &mut Self,
        _: &ZwlrVirtualPointerV1,
        _: <ZwlrVirtualPointerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for StubState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for StubState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct VirtualInput {
    conn: Connection,
    pointer: ZwlrVirtualPointerV1,
    keyboard: ZwpVirtualKeyboardV1,
    time_ms: u32,
}

impl VirtualInput {
    fn connect(socket: &Path) -> Self {
        let stream = std::os::unix::net::UnixStream::connect(socket)
            .expect("connect virtual input to Wayland socket");
        let conn = Connection::from_socket(stream).expect("create Wayland Connection");
        let (globals, mut queue) =
            registry_queue_init::<StubState>(&conn).expect("init virtual input registry");
        let qh = queue.handle();

        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ()).expect("bind wl_seat");
        let ptr_mgr: ZwlrVirtualPointerManagerV1 = globals
            .bind(&qh, 1..=2, ())
            .expect("bind zwlr_virtual_pointer_manager_v1");
        let kbd_mgr: ZwpVirtualKeyboardManagerV1 = globals
            .bind(&qh, 1..=1, ())
            .expect("bind zwp_virtual_keyboard_manager_v1");

        let pointer = ptr_mgr.create_virtual_pointer(Some(&seat), &qh, ());
        let keyboard = kbd_mgr.create_virtual_keyboard(&seat, &qh, ());

        let mut km_file = tempfile::tempfile().expect("create temp keymap file");
        km_file.write_all(TEST_KEYMAP).expect("write test keymap");
        km_file.write_all(&[0]).expect("write NUL terminator");
        km_file.flush().expect("flush test keymap");
        let size = u32::try_from(TEST_KEYMAP.len() + 1).expect("keymap size fits u32");
        keyboard.keymap(
            wl_keyboard::KeymapFormat::XkbV1 as u32,
            km_file.as_fd(),
            size,
        );

        let mut state = StubState;
        queue
            .roundtrip(&mut state)
            .expect("roundtrip virtual input");

        Self {
            conn,
            pointer,
            keyboard,
            time_ms: 100,
        }
    }

    fn tick(&mut self) -> u32 {
        self.time_ms += 10;
        self.time_ms
    }

    fn drag(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, width: u32, height: u32) {
        let t = self.tick();
        self.pointer.motion_absolute(t, x0, y0, width, height);
        self.pointer.frame();
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(30));

        let t = self.tick();
        self.pointer
            .button(t, BTN_LEFT, wl_pointer::ButtonState::Pressed);
        self.pointer.frame();
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(30));

        let t = self.tick();
        self.pointer.motion_absolute(t, x1, y1, width, height);
        self.pointer.frame();
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(30));

        let t = self.tick();
        self.pointer
            .button(t, BTN_LEFT, wl_pointer::ButtonState::Released);
        self.pointer.frame();
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(80));
    }

    fn key(&mut self, evdev: u32, shifted: bool) {
        if shifted {
            self.keyboard.modifiers(1, 0, 0, 0);
        }
        let t1 = self.tick();
        self.keyboard.key(t1, evdev, 1);
        let t2 = self.tick();
        self.keyboard.key(t2, evdev, 0);
        if shifted {
            self.keyboard.modifiers(0, 0, 0, 0);
        }
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(15));
    }

    fn type_text(&mut self, s: &str) {
        for ch in s.chars() {
            let (code, shifted) = ascii_to_evdev(ch);
            self.key(code, shifted);
        }
    }
}

struct DecodedPng {
    width: u32,
    height: u32,
    color_type: png::ColorType,
    data: Vec<u8>,
}

impl DecodedPng {
    fn rgb(&self, x: u32, y: u32) -> u32 {
        let bpp = match self.color_type {
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            other => panic!("unexpected PNG color type: {other:?}"),
        };
        let i = (y as usize * self.width as usize + x as usize) * bpp;
        (u32::from(self.data[i]) << 16)
            | (u32::from(self.data[i + 1]) << 8)
            | u32::from(self.data[i + 2])
    }
}

fn decode_png_file(path: &Path) -> DecodedPng {
    let file = File::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().expect("read PNG header");
    let mut buf = vec![0u8; reader.output_buffer_size().expect("PNG output size")];
    let info = reader.next_frame(&mut buf).expect("decode PNG frame");
    buf.truncate(info.buffer_size());
    DecodedPng {
        width: info.width,
        height: info.height,
        color_type: info.color_type,
        data: buf,
    }
}

fn create_wl_copy_stub(dir: &Path) -> PathBuf {
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).expect("create stub bin dir");
    let stub = bin_dir.join("wl-copy");
    fs::write(&stub, "#!/bin/sh\ncat > \"$VSHOT_CLIP_OUT\"\n").expect("write wl-copy stub");
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod wl-copy stub");
    bin_dir
}

fn find_wayland_socket(dir: &Path) -> Option<String> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let s = name.to_str()?;
        if s.starts_with("wayland-") && !s.ends_with(".lock") {
            return Some(s.to_string());
        }
    }
    None
}

fn command_exists(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

fn wait_for_overlay(river: &HeadlessRiver, bar_x: u32, bar_y: u32) -> DecodedPng {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let shot = river.grim("poll.png");
        if shot.rgb(bar_x, bar_y) == WAYLAND_THEME.bar {
            return shot;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for vshot overlay status bar at ({bar_x}, {bar_y}); got {:#08x}",
            shot.rgb(bar_x, bar_y)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn headless_wayland_select_save_and_yank() {
    let Some(river) = HeadlessRiver::start(1) else {
        eprintln!("skipping headless Wayland test: river or grim not installed");
        return;
    };

    let work = tempfile::Builder::new()
        .prefix("vw")
        .tempdir_in("/tmp")
        .expect("create work dir");
    let stub_bin = create_wl_copy_stub(work.path());
    let clip_out = work.path().join("clipboard.png");
    let save_out = work.path().join("saved.png");

    // Register virtual pointer & keyboard before starting vshot so seat capabilities exist immediately.
    let mut input = VirtualInput::connect(&river.socket_path());

    let mut vshot = river.spawn_vshot(&[], &stub_bin, &clip_out);

    // Wait for the overlay + status bar to render on the 1280x720 headless output.
    let initial = wait_for_overlay(&river, 1200, 710);
    assert_eq!((initial.width, initial.height), (1280, 720));
    let bar_has_text = (8..200).any(|x| (696..720).any(|y| initial.rgb(x, y) != WAYLAND_THEME.bar));
    assert!(bar_has_text, "expected status bar text in initial overlay");

    // Drag a selection from (100, 100) to (300, 250) -> inclusive 201x151 region.
    input.drag(100, 100, 300, 250, 1280, 720);

    let selected = river.grim("selected.png");
    // Top border of selection must match WAYLAND_THEME.border (#5fd4c4).
    assert_eq!(
        selected.rgb(200, 100),
        WAYLAND_THEME.border,
        "expected teal selection border at top edge"
    );

    // Save via `:w <save_out><Enter>`.
    let cmd = format!(":w {}", save_out.display());
    input.type_text(&cmd);
    input.key(28, false); // evdev KEY_ENTER

    let deadline = Instant::now() + Duration::from_secs(3);
    while !save_out.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for :w PNG output"
        );
        thread::sleep(Duration::from_millis(30));
    }
    let saved_png = decode_png_file(&save_out);
    assert!(
        (199..=203).contains(&saved_png.width) && (149..=153).contains(&saved_png.height),
        "unexpected saved selection size: {}x{}",
        saved_png.width,
        saved_png.height
    );

    // Copy to clipboard and exit via `y`.
    input.type_text("y");
    let status = vshot
        .wait_timeout(Duration::from_secs(3))
        .expect("vshot did not exit after pressing y");
    assert!(status.success(), "vshot exited with {status}");

    let clip_png = decode_png_file(&clip_out);
    assert_eq!(
        (clip_png.width, clip_png.height),
        (saved_png.width, saved_png.height),
        "clipboard PNG dimensions should match saved selection"
    );
}

#[test]
fn headless_wayland_multi_output_all_flag_and_esc() {
    let Some(river) = HeadlessRiver::start(2) else {
        eprintln!("skipping headless Wayland multi-output test: river or grim not installed");
        return;
    };

    let work = tempfile::Builder::new()
        .prefix("va")
        .tempdir_in("/tmp")
        .expect("create work dir");
    let stub_bin = create_wl_copy_stub(work.path());
    let clip_out = work.path().join("all.png");

    let mut input = VirtualInput::connect(&river.socket_path());

    // Invoke with legacy single-dash `-all` (used by dwm / river-classic configs).
    let mut vshot = river.spawn_vshot(&["-all"], &stub_bin, &clip_out);

    let shot = wait_for_overlay(&river, 1200, 710);
    assert_eq!((shot.width, shot.height), (2560, 720));
    // Both outputs must display the status bar under `-all`.
    assert_eq!(shot.rgb(1200, 710), WAYLAND_THEME.bar);
    assert_eq!(shot.rgb(2500, 710), WAYLAND_THEME.bar);

    // Drag a selection spanning across the boundary between output 0 (0..1280) and output 1 (1280..2560).
    input.drag(1180, 100, 1380, 250, 2560, 720);
    let with_sel = river.grim("all_sel.png");
    // Border must render on BOTH outputs across the monitor boundary.
    assert_eq!(with_sel.rgb(1220, 100), WAYLAND_THEME.border);
    assert_eq!(with_sel.rgb(1340, 100), WAYLAND_THEME.border);

    input.key(1, false); // evdev KEY_ESC -> clears selection, keeps vshot running
    thread::sleep(Duration::from_millis(120));
    let cleared = river.grim("all_cleared.png");
    assert_ne!(
        cleared.rgb(1220, 100),
        WAYLAND_THEME.border,
        "Esc should clear selection border on left output"
    );
    assert_ne!(
        cleared.rgb(1340, 100),
        WAYLAND_THEME.border,
        "Esc should clear selection border on right output"
    );

    // Press `y` with no selection -> yanks full multi-output 2560x720 capture and exits.
    input.type_text("y");
    let status = vshot
        .wait_timeout(Duration::from_secs(3))
        .expect("vshot -all did not exit after y");
    assert!(status.success(), "vshot -all exited with {status}");

    let clip_png = decode_png_file(&clip_out);
    assert_eq!((clip_png.width, clip_png.height), (2560, 720));
}
