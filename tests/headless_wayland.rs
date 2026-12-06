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

struct ChildGuard {
    child: Child,
    stderr_log: Option<PathBuf>,
}

impl ChildGuard {
    fn new(child: Child, stderr_log: Option<PathBuf>) -> Self {
        Self { child, stderr_log }
    }

    fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("try_wait child")
    }

    fn wait_timeout(&mut self, timeout: Duration) -> Option<std::process::ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = self.try_wait() {
                return Some(status);
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }

    fn read_stderr(&self) -> String {
        self.stderr_log
            .as_ref()
            .and_then(|p| fs::read_to_string(p).ok())
            .unwrap_or_default()
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct HeadlessRiver {
    // Declared before `runtime_dir`/`config_dir` so river is terminated before temp dirs drop.
    _river: ChildGuard,
    socket_name: String,
    runtime_dir: TempDir,
    config_dir: TempDir,
}

impl HeadlessRiver {
    /// Starts the session, or returns `None` when a required tool is missing and
    /// `VSHOT_ALLOW_SKIP_HEADLESS=1` is set. Panics when a tool is missing otherwise.
    fn start(outputs: u32) -> Option<Self> {
        // River 0.5 requires a window manager binding `river_layer_shell_v1` to keep
        // wlr-layer-shell overlays alive. Start `swm` directly with `-c` and an isolated
        // empty XDG_CONFIG_HOME so the user's personal river init script is never executed.
        if !require_headless_tools() {
            return None;
        }

        // Keep XDG_RUNTIME_DIR short (Unix sockets cap sun_path at 108 bytes).
        let runtime_dir = tempfile::Builder::new()
            .prefix("vs")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("create private XDG_RUNTIME_DIR");
        let config_dir = tempfile::Builder::new()
            .prefix("vc")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .expect("create private XDG_CONFIG_HOME");

        let child = Command::new("river")
            .args(["-no-xwayland", "-c", "exec swm -config /dev/null"])
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("RUST_LOG")
            .env("XDG_RUNTIME_DIR", runtime_dir.path())
            .env("XDG_CONFIG_HOME", config_dir.path())
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .env("WLR_HEADLESS_OUTPUTS", outputs.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn headless river");
        let guard = ChildGuard::new(child, None);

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
            thread::sleep(Duration::from_millis(20));
        };

        // Wait until swm binds river's WM/layer-shell socket (created in our private runtime dir).
        let swm_sock = runtime_dir
            .path()
            .join(format!("stream-{socket_name}.sock"));
        while !swm_sock.exists() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for swm socket {}",
                swm_sock.display()
            );
            thread::sleep(Duration::from_millis(20));
        }

        Some(Self {
            _river: guard,
            socket_name,
            runtime_dir,
            config_dir,
        })
    }

    fn socket_path(&self) -> PathBuf {
        self.runtime_dir.path().join(&self.socket_name)
    }

    fn grim(&self, filename: &str) -> DecodedPng {
        let out = self.runtime_dir.path().join(filename);
        let status = Command::new("grim")
            .arg(&out)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env("XDG_RUNTIME_DIR", self.runtime_dir.path())
            .env("XDG_CONFIG_HOME", self.config_dir.path())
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

        let log_path = self.runtime_dir.path().join("vshot.stderr.log");
        let log_file = File::create(&log_path).expect("create vshot stderr log");

        let child = Command::new(env!("CARGO_BIN_EXE_vshot"))
            .args(args)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("RUST_LOG")
            .env("XDG_RUNTIME_DIR", self.runtime_dir.path())
            .env("XDG_CONFIG_HOME", self.config_dir.path())
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env("PATH", new_path)
            .env("VSHOT_CLIP_OUT", clip_out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file))
            .spawn()
            .expect("spawn vshot");
        ChildGuard::new(child, Some(log_path))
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

    fn move_to(&mut self, x: u32, y: u32, width: u32, height: u32) {
        let t = self.tick();
        self.pointer.motion_absolute(t, x, y, width, height);
        self.pointer.frame();
        self.conn.flush().unwrap();
    }

    fn drag(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, width: u32, height: u32) {
        self.move_to(x0, y0, width, height);
        thread::sleep(Duration::from_millis(30));

        let t = self.tick();
        self.pointer
            .button(t, BTN_LEFT, wl_pointer::ButtonState::Pressed);
        self.pointer.frame();
        self.conn.flush().unwrap();
        thread::sleep(Duration::from_millis(30));

        self.move_to(x1, y1, width, height);
        thread::sleep(Duration::from_millis(30));

        let t = self.tick();
        self.pointer
            .button(t, BTN_LEFT, wl_pointer::ButtonState::Released);
        self.pointer.frame();
        self.conn.flush().unwrap();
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

fn try_decode_png_file(path: &Path) -> Result<DecodedPng, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| "missing PNG output buffer size".to_string())?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    buf.truncate(info.buffer_size());
    Ok(DecodedPng {
        width: info.width,
        height: info.height,
        color_type: info.color_type,
        data: buf,
    })
}

fn decode_png_file(path: &Path) -> DecodedPng {
    try_decode_png_file(path).unwrap_or_else(|e| panic!("decode {}: {e}", path.display()))
}

fn wait_for_png_file(path: &Path, vshot: &mut ChildGuard, timeout: Duration) -> DecodedPng {
    let deadline = Instant::now() + timeout;
    let mut last_err = String::from("file not yet created");
    while Instant::now() < deadline {
        match try_decode_png_file(path) {
            Ok(img) => return img,
            Err(err) => last_err = err,
        }
        if let Some(status) = vshot.try_wait() {
            panic!(
                "vshot exited early with {status} while waiting for {} (stderr: {})",
                path.display(),
                vshot.read_stderr()
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
    panic!(
        "timed out waiting for valid PNG at {}: {last_err} (stderr: {})",
        path.display(),
        vshot.read_stderr()
    );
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

/// Tools the headless session needs on `PATH`.
const HEADLESS_TOOLS: [&str; 3] = ["river", "swm", "grim"];

/// Opt-out that lets the headless tests skip when a required tool is missing.
const ALLOW_SKIP_ENV: &str = "VSHOT_ALLOW_SKIP_HEADLESS";

/// Returns whether every headless tool is installed. When one is missing, returns
/// `false` only if `VSHOT_ALLOW_SKIP_HEADLESS=1` is set, and panics otherwise so a
/// missing tool never passes silently.
fn require_headless_tools() -> bool {
    let missing: Vec<&str> = HEADLESS_TOOLS
        .into_iter()
        .filter(|tool| !command_exists(tool))
        .collect();
    if missing.is_empty() {
        return true;
    }
    let missing = missing.join(", ");
    assert!(
        std::env::var_os(ALLOW_SKIP_ENV).is_some_and(|v| v == "1"),
        "headless Wayland tests need {missing} on PATH; install them or set {ALLOW_SKIP_ENV}=1 to skip"
    );
    eprintln!("skipping headless Wayland test: {missing} not installed ({ALLOW_SKIP_ENV}=1)");
    false
}

fn command_exists(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| {
        fs::metadata(dir.join(name))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    })
}

fn wait_for_grim<F>(
    river: &HeadlessRiver,
    vshot: &mut ChildGuard,
    desc: &str,
    pred: F,
) -> DecodedPng
where
    F: Fn(&DecodedPng) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let shot = river.grim("poll.png");
        if pred(&shot) {
            return shot;
        }
        if let Some(status) = vshot.try_wait() {
            panic!(
                "vshot exited early with {status} while waiting for {desc} (stderr: {})",
                vshot.read_stderr()
            );
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {desc} (stderr: {})",
            vshot.read_stderr()
        );
        thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn headless_wayland_select_save_and_yank() {
    let Some(river) = HeadlessRiver::start(1) else {
        return;
    };

    let work = tempfile::Builder::new()
        .prefix("vw")
        .tempdir_in("/tmp")
        .expect("create work dir");
    let stub_bin = create_wl_copy_stub(work.path());
    let clip_out = work.path().join("clipboard.png");
    let save_out = work.path().join("saved.png");

    // Capture baseline background before vshot maps its overlay.
    let baseline = river.grim("before.png");
    assert_eq!((baseline.width, baseline.height), (1280, 720));

    // Register virtual pointer & keyboard before starting vshot so seat capabilities exist immediately.
    let mut input = VirtualInput::connect(&river.socket_path());

    let mut vshot = river.spawn_vshot(&[], &stub_bin, &clip_out);

    let initial = wait_for_grim(&river, &mut vshot, "initial status bar", |shot| {
        shot.rgb(1200, 710) == WAYLAND_THEME.bar
    });
    assert_eq!((initial.width, initial.height), (1280, 720));
    let bar_has_text = (8..200).any(|x| (696..720).any(|y| initial.rgb(x, y) != WAYLAND_THEME.bar));
    assert!(bar_has_text, "expected status bar text in initial overlay");

    // Drag a selection from (100, 100) to (300, 250) -> exact inclusive 201x151 region.
    input.drag(100, 100, 300, 250, 1280, 720);

    let selected = wait_for_grim(&river, &mut vshot, "selection border", |shot| {
        shot.rgb(200, 100) == WAYLAND_THEME.border
    });
    // Interior of selection should remain unmodified baseline color.
    assert_eq!(selected.rgb(200, 175), baseline.rgb(200, 175));

    // Save via `:w <save_out><Enter>`.
    let cmd = format!(":w {}", save_out.display());
    input.type_text(&cmd);
    input.key(28, false); // evdev KEY_ENTER

    let saved_png = wait_for_png_file(&save_out, &mut vshot, Duration::from_secs(3));
    assert_eq!(
        (saved_png.width, saved_png.height),
        (201, 151),
        "saved selection dimensions must be exact inclusive 201x151"
    );
    assert_eq!(
        saved_png.rgb(100, 75),
        baseline.rgb(200, 175),
        "saved selection pixel must match original captured screen"
    );

    // Copy to clipboard and exit via `y`.
    input.type_text("y");
    let status = vshot
        .wait_timeout(Duration::from_secs(3))
        .unwrap_or_else(|| {
            panic!(
                "vshot did not exit after pressing y (stderr: {})",
                vshot.read_stderr()
            )
        });
    assert!(status.success(), "vshot exited with {status}");

    let clip_png = decode_png_file(&clip_out);
    assert_eq!((clip_png.width, clip_png.height), (201, 151));
    assert_eq!(clip_png.data, saved_png.data);
}

#[test]
fn headless_wayland_multi_output_all_flag_and_esc() {
    let Some(river) = HeadlessRiver::start(2) else {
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

    let shot = wait_for_grim(&river, &mut vshot, "dual-output -all status bars", |s| {
        s.width == 2560
            && s.height == 720
            && s.rgb(1200, 710) == WAYLAND_THEME.bar
            && s.rgb(2500, 710) == WAYLAND_THEME.bar
    });
    assert_eq!((shot.width, shot.height), (2560, 720));

    // Drag a selection spanning across output 0 (0..1280) and output 1 (1280..2560).
    input.drag(1180, 100, 1380, 250, 2560, 720);
    wait_for_grim(&river, &mut vshot, "cross-monitor selection border", |s| {
        s.rgb(1220, 100) == WAYLAND_THEME.border && s.rgb(1340, 100) == WAYLAND_THEME.border
    });

    // Esc clears the selection while keeping vshot running.
    input.key(1, false); // evdev KEY_ESC
    wait_for_grim(&river, &mut vshot, "selection cleared by Esc", |s| {
        s.rgb(1220, 100) != WAYLAND_THEME.border && s.rgb(1340, 100) != WAYLAND_THEME.border
    });

    // Press `y` with no selection -> yanks full multi-output 2560x720 capture and exits.
    input.type_text("y");
    let status = vshot
        .wait_timeout(Duration::from_secs(3))
        .unwrap_or_else(|| {
            panic!(
                "vshot -all did not exit after y (stderr: {})",
                vshot.read_stderr()
            )
        });
    assert!(status.success(), "vshot -all exited with {status}");

    let clip_png = decode_png_file(&clip_out);
    assert_eq!((clip_png.width, clip_png.height), (2560, 720));
}

#[test]
fn headless_wayland_per_output_shows_single_active_bar() {
    let Some(river) = HeadlessRiver::start(2) else {
        return;
    };

    let work = tempfile::Builder::new()
        .prefix("vp")
        .tempdir_in("/tmp")
        .expect("create work dir");
    let stub_bin = create_wl_copy_stub(work.path());
    let clip_out = work.path().join("single.png");

    let mut input = VirtualInput::connect(&river.socket_path());
    let mut vshot = river.spawn_vshot(&[], &stub_bin, &clip_out);

    // Move pointer onto output 0 and wait for the status bar ONLY on output 0.
    input.move_to(200, 200, 2560, 720);
    wait_for_grim(&river, &mut vshot, "single active bar on output 0", |s| {
        s.width == 2560
            && s.rgb(1200, 710) == WAYLAND_THEME.bar
            && s.rgb(2500, 710) != WAYLAND_THEME.bar
    });

    // Move pointer onto output 1 and verify the status bar moves exclusively to output 1.
    input.move_to(1600, 200, 2560, 720);
    wait_for_grim(&river, &mut vshot, "single active bar on output 1", |s| {
        s.rgb(1200, 710) != WAYLAND_THEME.bar && s.rgb(2500, 710) == WAYLAND_THEME.bar
    });

    // Pressing `y` without `--all` copies only the active 1280x720 output.
    input.type_text("y");
    let status = vshot
        .wait_timeout(Duration::from_secs(3))
        .unwrap_or_else(|| {
            panic!(
                "vshot did not exit after y (stderr: {})",
                vshot.read_stderr()
            )
        });
    assert!(status.success(), "vshot exited with {status}");

    let clip_png = decode_png_file(&clip_out);
    assert_eq!((clip_png.width, clip_png.height), (1280, 720));
}
