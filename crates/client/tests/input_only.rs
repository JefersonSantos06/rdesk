//! Keyboard and mouse only, end to end: the host offers moves by an offset, takes them and
//! the rest of the input, and sends no picture.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdesk_client::conn::{self, ConnectOpts, Extensions, PasswordAnswer, UiEvent};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::{Feature, InputEvent, MouseButton};

const PASSWORD: &str = "correct horse battery staple";

struct Session {
    _dir: tempfile::TempDir,
    host: HostHandle,
    handle: conn::Handle,
    rx: mpsc::Receiver<UiEvent>,
}

/// A host on this computer (`fake_input`: or not, moving this computer's own pointer) and a
/// keyboard and mouse only session to it, once the host has listed what it offers.
async fn connect(fake_input: bool) -> (Session, Vec<Feature>) {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: one test of this binary runs at a time (the other only with `--ignored`); set
    // before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let fp = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&HostConfig { port, ..Default::default() }).unwrap();
    let host = HostHandle::start(
        RunOpts { fake_capture: true, fake_input, ..Default::default() },
        &tokio::runtime::Handle::current(),
        Reporter::silent(),
    );
    for _ in 0..100 {
        if matches!(host.status().state, HostState::Listening(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (tx, rx) = mpsc::channel::<UiEvent>();
    let opts = rdesk_client::input_only::connect_opts(ConnectOpts {
        name: format!("input-only-test-{}", std::process::id()),
        ask_password_in_ui: true,
        entry: HostEntry { addr: format!("127.0.0.1:{port}"), auth: AuthPref::Password, ..Default::default() },
        id: fp,
        machine: None,
        monitor: None,
        transport: TransportTuning::default(),
        net: NetworkConfig::default(),
        clipboard: true,
        video: true,
        extensions: Extensions { cursor: true, auto_quality: true, ..Default::default() },
        device_key: None,
        audio: None,
        group: false,
    });
    assert!(!opts.video && opts.audio.is_none());
    let handle = conn::spawn(opts, move |ev| {
        if let UiEvent::PasswordNeeded { reply, .. } = &ev {
            reply.send(Some(PasswordAnswer { password: zeroize::Zeroizing::new(PASSWORD.into()), remember: false }));
        }
        let _ = tx.send(ev);
    });

    let mut features = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline && features.is_none() {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(UiEvent::Extensions(f)) => features = Some(f),
            Ok(UiEvent::Fatal(m)) => panic!("session failed: {m}"),
            _ => {}
        }
    }
    let features = features.expect("no answer on the extensions stream");
    (Session { _dir: dir, host, handle, rx }, features)
}

impl Session {
    async fn close(self) {
        self.handle.cmd.send(conn::Cmd::Quit).unwrap();
        let handle = self.handle;
        let _ = tokio::task::spawn_blocking(move || handle.thread.join()).await;
        self.host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn keyboard_and_mouse_only_moves_the_pointer_with_no_picture() {
    let (s, features) = connect(true).await;
    let (handle, rx) = (&s.handle, &s.rx);
    assert!(features.contains(&Feature::RelativeMouse), "{features:?}");

    // Moves by an offset, clicks, keys and the wheel: the session takes them and stays up.
    for (dx, dy) in [(10, 0), (0, -10), (-3, 7), (i16::MAX, i16::MIN)] {
        handle.cmd.send(conn::Cmd::Input(InputEvent::MouseMoveBy { dx, dy })).unwrap();
    }
    handle.cmd.send(conn::Cmd::Input(InputEvent::MouseButton { button: MouseButton::Left, down: true })).unwrap();
    handle.cmd.send(conn::Cmd::Input(InputEvent::MouseButton { button: MouseButton::Left, down: false })).unwrap();
    handle.cmd.send(conn::Cmd::Input(InputEvent::Scroll { dx: 0.0, dy: -1.0 })).unwrap();
    handle.cmd.send(conn::Cmd::Input(InputEvent::ReleaseAll)).unwrap();

    // No picture and no pointer reports come, and nothing drops the session.
    let quiet = Instant::now() + Duration::from_secs(3);
    while Instant::now() < quiet {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(UiEvent::Fatal(m)) => panic!("session failed: {m}"),
            Ok(UiEvent::Reconnecting { .. }) => panic!("the session dropped after moves by an offset"),
            Ok(UiEvent::Cursor { .. }) => panic!("a pointer report came with no picture asked for"),
            _ => {}
        }
        assert!(conn::take_frame(&handle.view).is_none(), "a picture came in a keyboard and mouse only session");
    }

    s.close().await;
}

/// This computer's own pointer moves by the offsets sent (it is put back afterwards). Run by
/// hand, at a computer nobody is using: `cargo test -p rdesk-client --test input_only -- --ignored`.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "moves this computer's pointer"]
async fn the_pointer_here_moves_by_the_offsets_sent() {
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
    fn at() -> (i32, i32) {
        let mut p = POINT { x: 0, y: 0 };
        // SAFETY: a valid POINT to fill.
        unsafe { GetCursorPos(&mut p) };
        (p.x, p.y)
    }

    let (s, features) = connect(false).await;
    assert!(features.contains(&Feature::RelativeMouse), "{features:?}");
    let before = at();
    // Away from the screen's edges, so the whole move fits.
    // SAFETY: plain call.
    unsafe { SetCursorPos(400, 400) };
    std::thread::sleep(Duration::from_millis(100));
    let start = at();
    for (dx, dy) in [(30, 0), (0, 20), (-5, 5)] {
        s.handle.cmd.send(conn::Cmd::Input(InputEvent::MouseMoveBy { dx, dy })).unwrap();
    }
    let want = (start.0 + 25, start.1 + 25);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && at() != want {
        std::thread::sleep(Duration::from_millis(50));
    }
    let got = at();
    // SAFETY: plain call.
    unsafe { SetCursorPos(before.0, before.1) };
    s.close().await;
    assert_eq!(got, want, "started at {start:?}");
}
