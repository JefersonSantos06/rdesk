//! What a computer allows (`[allow]` in host.toml) caps every session: a login that may do
//! everything only sees the screen when keyboard, mouse and files are off there, and the
//! extensions offer nothing that needs them (restarting, locking).

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdesk_client::conn::{self, ConnectOpts, Extensions, PasswordAnswer, UiEvent};
use rdesk_common::config::{AllowConfig, AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::Feature;

const PASSWORD: &str = "correct horse battery staple";

#[tokio::test(flavor = "multi_thread")]
async fn the_computer_caps_what_sessions_may_do() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let fp = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let allow = AllowConfig { input: false, files: false, restart: false, ..Default::default() };
    rdesk_host::admin::save_config(&HostConfig { port, allow, ..Default::default() }).unwrap();
    let host = HostHandle::start(
        RunOpts { fake_capture: true, fake_input: true, ..Default::default() },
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
    let opts = ConnectOpts {
        name: format!("limits-test-{}", std::process::id()),
        ask_password_in_ui: true,
        entry: HostEntry { addr: format!("127.0.0.1:{port}"), auth: AuthPref::Password, ..Default::default() },
        id: fp,
        machine: None,
        monitor: None,
        transport: TransportTuning::default(),
        net: NetworkConfig::default(),
        clipboard: false,
        video: true,
        extensions: Extensions { auto_quality: true, ..Default::default() },
        device_key: None,
        audio: None,
        group: false,
    };
    let handle = conn::spawn(opts, move |ev| {
        if let UiEvent::PasswordNeeded { reply, .. } = &ev {
            reply.send(Some(PasswordAnswer { password: zeroize::Zeroizing::new(PASSWORD.into()), remember: false }));
        }
        let _ = tx.send(ev);
    });

    let deadline = Instant::now() + Duration::from_secs(30);
    let (mut access, mut features, mut picture) = (None, None, false);
    while Instant::now() < deadline && (access.is_none() || features.is_none() || !picture) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(UiEvent::Access(a)) => access = Some(a),
            Ok(UiEvent::Extensions(f)) => features = Some(f),
            Ok(UiEvent::Fatal(m)) => panic!("session failed: {m}"),
            _ => {}
        }
        picture |= conn::take_frame(&handle.view).is_some();
    }
    // A password login may do everything; this computer allows only seeing (and a terminal).
    let access = access.expect("no access came");
    assert!(access.screen && !access.input && !access.files, "{access:?}");
    let features = features.expect("no answer on the extensions stream");
    for f in [Feature::Power, Feature::Lock, Feature::BlockInput, Feature::Privacy, Feature::LockKeys] {
        assert!(!features.contains(&f), "{f:?} offered without keyboard and mouse: {features:?}");
    }
    assert!(picture, "the screen is still shown");

    handle.cmd.send(conn::Cmd::Quit).unwrap();
    let _ = tokio::task::spawn_blocking(move || handle.thread.join()).await;
    host.shutdown().await;
}
