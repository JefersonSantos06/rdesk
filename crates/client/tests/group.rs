//! Keyboard-and-mouse group sessions on a real host: they live beside its one normal session
//! and beside each other, a group session reconnecting from the same client replaces itself,
//! and Disconnect at the computer ends them all.

use std::time::Duration;

use rdesk_common::auth::{self, ClientAuth, PasswordSource};
use rdesk_common::config::{HostConfig, NetworkConfig, TransportTuning};
use rdesk_common::transport::{self, Connection, ConnectionError, Endpoint, Role, close};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};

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
    let handle = HostHandle::start(
        RunOpts { fake_capture: true, fake_input: true, ..Default::default() },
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

    // a_group_session_reconnecting_replaces_itself: the first group client again.
    let g1_again = login(&host, &g1_ep, rdesk_proto::ALPN_GROUP).await;
    assert_eq!(code(closed_with(&g1).await), close::REPLACED);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(host.handle.status().group.len(), 2, "a group session piled up instead of replacing itself");
    assert!(normal.close_reason().is_none() && g2.close_reason().is_none());

    // disconnect_ends_group_sessions_too: Disconnect at the computer ends every session.
    host.handle.disconnect();
    for c in [&normal, &g1_again, &g2] {
        assert_eq!(code(closed_with(c).await), close::KICKED);
    }
    host.handle.shutdown().await;
}
