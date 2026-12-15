//! A terminal through the session (as the app opens it) to a host that keeps shells: it
//! says it is reconnecting when the link drops instead of closing, and when the host comes
//! back without the shell (it restarted), it says so and ends.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdesk_client::conn::{self, ConnectOpts, Extensions, PasswordAnswer, Status, UiEvent};
use rdesk_client::terminal::{TermEvent, TerminalLink};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::TermClient;

const PASSWORD: &str = "correct horse battery staple";

async fn start_host() -> HostHandle {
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
    host
}

/// The next session event worth looking at.
fn wait_for<T>(rx: &mpsc::Receiver<UiEvent>, what: &str, mut f: impl FnMut(UiEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(UiEvent::Fatal(m)) => panic!("session failed: {m}"),
            Ok(e) => {
                if let Some(t) = f(e) {
                    return t;
                }
            }
            Err(_) => {}
        }
    }
    panic!("{what}");
}

/// Terminal events until `f` takes one, answering the shell's questions on the way.
async fn until<T>(link: &mut TerminalLink, what: &str, mut f: impl FnMut(&TermEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let e = match tokio::time::timeout(left, link.rx.recv()).await {
            Ok(Some(e)) => e,
            Ok(None) => panic!("the terminal closed ({what})"),
            Err(_) => panic!("nothing more from the terminal ({what})"),
        };
        if let TermEvent::Output(b) = &e {
            let reply = rdesk_client::terminal::answers(b, (0, 0));
            if !reply.is_empty() {
                let _ = link.tx.send(TermClient::Input(reply));
            }
        }
        if let Some(t) = f(&e) {
            return t;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dropped_link_does_not_close_the_terminal() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let fp = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&HostConfig { port, ..Default::default() }).unwrap();
    let host = start_host().await;

    let (tx, rx) = mpsc::channel::<UiEvent>();
    let opts = ConnectOpts {
        name: format!("term-reconnect-test-{}", std::process::id()),
        ask_password_in_ui: true,
        entry: HostEntry { addr: format!("127.0.0.1:{port}"), auth: AuthPref::Password, ..Default::default() },
        id: fp,
        machine: None,
        monitor: None,
        transport: TransportTuning::default(),
        net: NetworkConfig::default(),
        clipboard: false,
        video: false,
        extensions: Extensions::default(),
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
    let features = wait_for(&rx, "the host's extensions never came", |e| match e {
        UiEvent::Extensions(f) => Some(f),
        _ => None,
    });
    assert!(features.contains(&rdesk_proto::Feature::KeptTerminal), "{features:?}");

    handle.cmd.send(conn::Cmd::OpenTerminal { cols: 100, rows: 30, admin: false }).unwrap();
    let slot = wait_for(&rx, "no terminal", |e| match e {
        UiEvent::Terminal { result, .. } => Some(result.expect("the terminal did not open")),
        _ => None,
    });
    let mut link = slot.0.lock().unwrap().take().unwrap();
    until(&mut link, "starting", |e| match e {
        TermEvent::Started { .. } => Some(()),
        TermEvent::Error(e) => panic!("the terminal did not start: {e}"),
        _ => None,
    })
    .await;

    // The host goes away: the terminal waits instead of closing.
    host.shutdown().await;
    until(&mut link, "the link dropped", |e| match e {
        TermEvent::Reconnecting => Some(()),
        TermEvent::Output(_) => None,
        other => panic!("not waiting for the link: {other:?}"),
    })
    .await;
    // Keys typed meanwhile are not sent (nor kept for later).
    link.tx.send(TermClient::Input(b"echo typed-while-away\r".to_vec())).unwrap();

    // Back, but restarted: the shell is gone, and the terminal says so.
    let host = start_host().await;
    wait_for(&rx, "not connected again", |e| matches!(e, UiEvent::Status(Status::Connected { .. })).then_some(()));
    let why = until(&mut link, "reattaching", |e| match e {
        TermEvent::Error(e) => Some(e.clone()),
        TermEvent::Reattached { .. } => panic!("a restarted host still had the shell"),
        _ => None,
    })
    .await;
    assert!(why.contains("no longer open"), "{why}");
    assert!(
        tokio::time::timeout(Duration::from_secs(5), link.rx.recv()).await.unwrap().is_none(),
        "the terminal ends there"
    );

    handle.cmd.send(conn::Cmd::Quit).unwrap();
    let _ = tokio::task::spawn_blocking(move || handle.thread.join()).await;
    host.shutdown().await;
}
