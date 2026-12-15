//! Keyboard-and-mouse group sessions on a real host: they live beside its one normal session
//! and beside each other, hear the screens and their edge pushes, a group session reconnecting
//! from the same client replaces itself, and Disconnect at the computer ends them all.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdesk_client::conn::{self, ConnectOpts, Extensions, PasswordAnswer, UiEvent};
use rdesk_common::auth::{self, ClientAuth, PasswordSource};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_common::transport::{self, Connection, ConnectionError, Endpoint, Role, close};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::{
    EXT_REV, ExtClient, ExtHost, Feature, GroupMsg, InputEvent, Key, MAX_CONTROL_MSG, MouseButton, ScreenRect, Side,
    StreamOpen, expect_msg, read_msg, write_msg,
};

const PASSWORD: &str = "correct horse battery staple";

struct Host {
    _dir: tempfile::TempDir,
    handle: HostHandle,
    id: [u8; 32],
    addr: String,
}

async fn start_host() -> Host {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let id = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&HostConfig { port, ..Default::default() }).unwrap();
    // Input goes to a backend that only remembers where it put the pointer: this test never
    // moves this computer's own.
    rdesk_host::input::set_input_backend(|| Box::<Remembers>::default(), Default::default());
    let handle = HostHandle::start(
        RunOpts { fake_capture: true, fake_input: false, ..Default::default() },
        &tokio::runtime::Handle::current(),
        Reporter::silent(),
    );
    for _ in 0..100 {
        if matches!(handle.status().state, HostState::Listening(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Host { _dir: dir, handle, id, addr: format!("127.0.0.1:{port}") }
}

/// Input that goes nowhere, keeping where the pointer was put.
#[derive(Default)]
struct Remembers {
    at: Option<(i32, i32)>,
}

impl rdesk_host::input::Backend for Remembers {
    fn key(&mut self, _: Key, _: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn mouse_abs(&mut self, x: i32, y: i32) -> anyhow::Result<()> {
        self.at = Some((x, y));
        Ok(())
    }
    fn button(&mut self, _: MouseButton, _: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn scroll(&mut self, _: i32, _: i32) -> anyhow::Result<()> {
        Ok(())
    }
    fn text(&mut self, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.at
    }
}

/// The extensions stream of `conn`, past its hello (and what the session may do).
async fn extensions(conn: &Connection) -> (transport::SendStream, transport::RecvStream) {
    let (mut w, mut r) = conn.open_bi().await.unwrap();
    write_msg(&mut w, &StreamOpen::Extensions).await.unwrap();
    write_msg(&mut w, &ExtClient::Hello { rev: EXT_REV }).await.unwrap();
    let ExtHost::Hello { .. } = expect_msg::<_, ExtHost>(&mut r, MAX_CONTROL_MSG).await.unwrap() else {
        panic!("no hello")
    };
    let ExtHost::Perms(_) = expect_msg::<_, ExtHost>(&mut r, MAX_CONTROL_MSG).await.unwrap() else {
        panic!("no perms")
    };
    (w, r)
}

/// The next message on an extensions stream, if one comes within `wait`.
async fn next(r: &mut transport::RecvStream, wait: Duration) -> Option<ExtHost> {
    tokio::time::timeout(wait, read_msg::<_, ExtHost>(r, MAX_CONTROL_MSG)).await.ok().map(|m| m.unwrap().unwrap())
}

/// A group session as the app opens one ([`ConnectOpts::group`]), and what it hears.
fn group_session(host: &Host) -> (conn::Handle, mpsc::Receiver<UiEvent>) {
    let (tx, rx) = mpsc::channel::<UiEvent>();
    let opts = rdesk_client::input_only::connect_opts(ConnectOpts {
        name: format!("group-test-{}", std::process::id()),
        ask_password_in_ui: true,
        entry: HostEntry { addr: host.addr.clone(), auth: AuthPref::Password, ..Default::default() },
        id: host.id,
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
    let opts = ConnectOpts { group: true, ..opts };
    let handle = conn::spawn(opts, move |ev| {
        if let UiEvent::PasswordNeeded { reply, .. } = &ev {
            reply.send(Some(PasswordAnswer { password: zeroize::Zeroizing::new(PASSWORD.into()), remember: false }));
        }
        let _ = tx.send(ev);
    });
    (handle, rx)
}

/// The first event `pick` takes within `wait` (a final error fails the test unless taken).
fn wait_for<T>(rx: &mpsc::Receiver<UiEvent>, wait: Duration, mut pick: impl FnMut(UiEvent) -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + wait;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(ev) => {
                let fatal = match &ev {
                    UiEvent::Fatal(m) => Some(m.clone()),
                    _ => None,
                };
                match (pick(ev), fatal) {
                    (Some(t), _) => return Some(t),
                    (None, Some(m)) => panic!("session failed: {m}"),
                    (None, None) => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

async fn client() -> Endpoint {
    transport::bind(None, &NetworkConfig::default(), &TransportTuning::default(), Role::Client).await.unwrap()
}

/// Log in from `ep` with this computer's password, as a normal or a group session.
async fn login(host: &Host, ep: &Endpoint, alpn: &[u8]) -> Connection {
    let c = transport::connect_as(
        ep,
        host.id,
        std::slice::from_ref(&host.addr),
        &NetworkConfig::default(),
        Duration::from_secs(10),
        alpn,
    )
    .await
    .unwrap();
    let (mut w, mut r) = c.conn.open_bi().await.unwrap();
    let mut creds = ClientAuth {
        client_name: "group-test".into(),
        resume: None,
        ticket: None,
        keys: None,
        key_filter: None,
        password: Some(PasswordSource::Fixed(zeroize::Zeroizing::new(PASSWORD.into()))),
    };
    auth::client_handshake(&mut r, &mut w, c.ek, c.host_fingerprint, &mut creds).await.unwrap();
    // The control stream stays open with the session.
    std::mem::forget((w, r));
    c.conn
}

async fn closed_with(conn: &Connection) -> ConnectionError {
    tokio::time::timeout(Duration::from_secs(15), conn.closed()).await.expect("not closed")
}

fn code(e: ConnectionError) -> rdesk_common::transport::VarInt {
    match e {
        ConnectionError::ApplicationClosed(a) => a.error_code,
        other => panic!("unexpected close: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn group_sessions_live_beside_the_normal_one() {
    let host = start_host().await;
    let (normal_ep, g1_ep, g2_ep) = (client().await, client().await, client().await);

    // A normal session and two group sessions, from three clients: all stay.
    let normal = login(&host, &normal_ep, rdesk_proto::ALPN).await;
    let g1 = login(&host, &g1_ep, rdesk_proto::ALPN_GROUP).await;
    let g2 = login(&host, &g2_ep, rdesk_proto::ALPN_GROUP).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    for (name, c) in [("normal", &normal), ("group 1", &g1), ("group 2", &g2)] {
        assert!(c.close_reason().is_none(), "the {name} session was closed: {:?}", c.close_reason());
    }
    assert_eq!(host.handle.status().group.len(), 2);
    assert!(host.handle.status().session.is_some());

    // a_group_session_hears_its_edges_and_enters_where_it_says, opened as the app does (the
    // fake capture's two screens, side by side).
    let (g3, g3_events) = group_session(&host);
    let screens = vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }, ScreenRect { x: 1280, y: 0, w: 800, h: 600 }];
    let features = wait_for(&g3_events, Duration::from_secs(30), |ev| match ev {
        UiEvent::Extensions(f) => Some(f),
        _ => None,
    })
    .expect("no answer on the extensions stream");
    assert!(features.contains(&Feature::Group) && !features.contains(&Feature::Video2), "{features:?}");
    let heard = wait_for(&g3_events, Duration::from_secs(5), |ev| match ev {
        UiEvent::GroupScreens { rects, exact } => Some((rects, exact)),
        _ => None,
    });
    assert_eq!(heard, Some((screens, true)));
    g3.cmd.send(conn::Cmd::Ext(ExtClient::EnterAt { x: 0, y: 300 })).unwrap();
    // After the entry is in (both go to the one input thread, but on two streams).
    tokio::time::sleep(Duration::from_millis(100)).await;
    g3.cmd.send(conn::Cmd::Input(InputEvent::MouseMoveBy { dx: -40, dy: 0 })).unwrap();
    let pushed = wait_for(&g3_events, Duration::from_secs(5), |ev| match ev {
        UiEvent::EdgePush { side, x, y } => Some((side, x, y)),
        _ => None,
    });
    assert_eq!(pushed, Some((Side::Left, 0, 300)));
    assert_eq!(host.handle.status().group.len(), 3);
    // The normal session hears neither.
    let (mut nw, mut nr) = extensions(&normal).await;
    if let Some(m) = next(&mut nr, Duration::from_secs(1)).await {
        assert!(!matches!(m, ExtHost::Screens { .. } | ExtHost::EdgePush { .. }), "the normal session got {m:?}");
    }

    // group_mail_reaches_the_hosts_status: a group session's mail lands in the host's status,
    // with who sent it; a normal session's does not.
    let (mut gw, mut gr) = g2.open_bi().await.unwrap();
    write_msg(&mut gw, &StreamOpen::Extensions).await.unwrap();
    write_msg(&mut gw, &ExtClient::Hello { rev: EXT_REV }).await.unwrap();
    let ExtHost::Hello { features, .. } = expect_msg::<_, ExtHost>(&mut gr, MAX_CONTROL_MSG).await.unwrap() else {
        panic!("no hello")
    };
    assert!(features.contains(&Feature::GroupMail), "{features:?}");
    write_msg(&mut nw, &ExtClient::Group(GroupMsg::Stop { id: 6 })).await.unwrap();
    write_msg(&mut gw, &ExtClient::Group(GroupMsg::Stop { id: 7 })).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while host.handle.status().group_mail.is_empty() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let mail = host.handle.status().group_mail;
    assert_eq!(mail.len(), 1, "{mail:?}");
    assert_eq!((mail[0].seq, mail[0].from_user, &mail[0].msg), (1, None, &GroupMsg::Stop { id: 7 }));
    assert!(mail[0].from.contains("group-test"), "{}", mail[0].from);

    // a_group_session_reconnecting_replaces_itself: the first group client again.
    let g1_again = login(&host, &g1_ep, rdesk_proto::ALPN_GROUP).await;
    assert_eq!(code(closed_with(&g1).await), close::REPLACED);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(host.handle.status().group.len(), 3, "a group session piled up instead of replacing itself");
    assert!(normal.close_reason().is_none() && g2.close_reason().is_none());

    // disconnect_ends_group_sessions_too: Disconnect at the computer ends every session.
    host.handle.disconnect();
    for c in [&normal, &g1_again, &g2] {
        assert_eq!(code(closed_with(c).await), close::KICKED);
    }
    let ended = wait_for(&g3_events, Duration::from_secs(15), |ev| match ev {
        UiEvent::Fatal(m) => Some(m),
        _ => None,
    });
    assert!(ended.is_some(), "the app's group session did not end");
    let _ = g3.cmd.send(conn::Cmd::Quit);
    let _ = tokio::task::spawn_blocking(move || g3.thread.join()).await;
    host.handle.shutdown().await;
}
