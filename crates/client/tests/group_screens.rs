//! A keyboard-and-mouse group session hears this computer's screens again when a monitor is
//! plugged in: its own binary, for its own screen source.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use rdesk_common::auth::{self, ClientAuth, PasswordSource};
use rdesk_common::config::{HostConfig, NetworkConfig, TransportTuning};
use rdesk_common::tiles::Frame;
use rdesk_common::transport::{self, Connection, Role};
use rdesk_host::capture::{Backend, InputRect, MonitorDesc};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::{
    EXT_REV, ExtClient, ExtHost, MAX_CONTROL_MSG, MonitorInfo, ScreenRect, StreamOpen, expect_msg, read_msg, write_msg,
};

const PASSWORD: &str = "correct horse battery staple";

/// A second monitor is plugged in.
static PLUGGED: AtomicBool = AtomicBool::new(false);

/// One 1920×1080 monitor, and a 1280×1024 one at its right once [`PLUGGED`].
struct Desk;

fn monitor(id: u32, x: i32, w: u32, h: u32) -> MonitorDesc {
    MonitorDesc {
        info: MonitorInfo { id, name: format!("m{id}"), x, y: 0, width: w, height: h, scale: 1.0, primary: id == 1 },
        input_rect: InputRect { x, y: 0, w, h },
    }
}

impl Backend for Desk {
    fn list(&mut self) -> Result<Vec<MonitorDesc>> {
        let mut list = vec![monitor(1, 0, 1920, 1080)];
        if PLUGGED.load(Ordering::SeqCst) {
            list.push(monitor(2, 1920, 1280, 1024));
        }
        Ok(list)
    }
    fn grab(&mut self, id: u32) -> Result<Frame> {
        match id {
            1 => Ok(Frame::new(1920, 1080)),
            2 => Ok(Frame::new(1280, 1024)),
            _ => anyhow::bail!("monitor {id} not found"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_monitor_plugged_in_reaches_the_group() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    rdesk_host::capture::set_screen_source(|| Box::new(Desk));
    let id = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&HostConfig { port, ..Default::default() }).unwrap();
    let handle = HostHandle::start(
        RunOpts { fake_capture: false, fake_input: true, ..Default::default() },
        &tokio::runtime::Handle::current(),
        Reporter::silent(),
    );
    for _ in 0..100 {
        if matches!(handle.status().state, HostState::Listening(_)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let ep = transport::bind(None, &NetworkConfig::default(), &TransportTuning::default(), Role::Client).await.unwrap();
    let conn = login(&ep, id, &format!("127.0.0.1:{port}")).await;
    let (mut w, mut r) = conn.open_bi().await.unwrap();
    write_msg(&mut w, &StreamOpen::Extensions).await.unwrap();
    write_msg(&mut w, &ExtClient::Hello { rev: EXT_REV }).await.unwrap();
    let ExtHost::Hello { .. } = expect_msg::<_, ExtHost>(&mut r, MAX_CONTROL_MSG).await.unwrap() else {
        panic!("no hello")
    };
    let ExtHost::Perms(_) = expect_msg::<_, ExtHost>(&mut r, MAX_CONTROL_MSG).await.unwrap() else {
        panic!("no perms")
    };

    let one = ScreenRect { x: 0, y: 0, w: 1920, h: 1080 };
    assert_eq!(next_screens(&mut r).await, Some((vec![one.clone()], true)));
    PLUGGED.store(true, Ordering::SeqCst);
    let two = ScreenRect { x: 1920, y: 0, w: 1280, h: 1024 };
    assert_eq!(next_screens(&mut r).await, Some((vec![one, two], true)));

    drop(w);
    handle.shutdown().await;
}

/// The next `Screens` on an extensions stream within 6 s.
async fn next_screens(r: &mut transport::RecvStream) -> Option<(Vec<ScreenRect>, bool)> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
    loop {
        let m = tokio::time::timeout_at(deadline, read_msg::<_, ExtHost>(r, MAX_CONTROL_MSG)).await.ok()?;
        if let ExtHost::Screens { rects, exact } = m.unwrap()? {
            return Some((rects, exact));
        }
    }
}

/// A group session from `ep`, logged in with this computer's password.
async fn login(ep: &transport::Endpoint, id: [u8; 32], addr: &str) -> Connection {
    let net = NetworkConfig::default();
    let c = transport::connect_as(ep, id, &[addr.to_string()], &net, Duration::from_secs(10), rdesk_proto::ALPN_GROUP)
        .await
        .unwrap();
    let (mut w, mut r) = c.conn.open_bi().await.unwrap();
    let mut creds = ClientAuth {
        client_name: "group-screens-test".into(),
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
