//! The computer marked "Ouvir aqui" plays the other computer's sound, through the group
//! sessions the driver already holds.

mod sound;

use std::sync::Arc;
use std::time::Duration;

use rdesk_client::conn::{ConnectOpts, Extensions};
use rdesk_client::extend::capture::Capture;
use rdesk_client::extend::driver::{self, Member, Setup};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_proto::{GroupMsg, GroupPlace, GroupPlan};
use sound::{PASSWORD, start_host, until};

const A: [u8; 32] = [7; 32];

/// One 20 ms Opus packet of silence every 20 ms, for as long as the receiver lives.
fn start_source() -> anyhow::Result<tokio::sync::mpsc::Receiver<Vec<u8>>> {
    let (tx, rx) = tokio::sync::mpsc::channel(10);
    std::thread::spawn(move || {
        let mut enc = opus::Encoder::new(48_000, opus::Channels::Stereo, opus::Application::Audio).unwrap();
        let silence = vec![0f32; 960 * 2];
        let mut out = vec![0u8; 4000];
        loop {
            let n = enc.encode_float(&silence, &mut out).unwrap();
            if tx.blocking_send(out[..n].to_vec()).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    Ok(rx)
}

fn opts(id: [u8; 32], addr: &str) -> ConnectOpts {
    ConnectOpts {
        name: "Casa".into(),
        ask_password_in_ui: true,
        entry: HostEntry { addr: addr.into(), auth: AuthPref::Password, ..Default::default() },
        id,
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
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_listener_hears_the_other_computer() {
    let secs = Duration::from_secs;
    rdesk_host::audio::set_source(rdesk_host::audio::Source { available: || true, start: start_source });
    let host = start_host(|port| HostConfig { port, ..Default::default() }).await;
    let b = host.id;
    let addr = host.addr.clone();
    let plan = GroupPlan {
        id: 1,
        owner: None,
        members: vec![
            GroupPlace { host: A, name: "Mac".into(), x: 0, y: 0, w: 1920, h: 1080 },
            GroupPlace { host: b, name: "Casa".into(), x: 1920, y: 0, w: 1280, h: 720 },
        ],
    };
    let capture: Result<Arc<dyn Capture>, String> = Err("test".into());
    let running = driver::start(
        Setup {
            me: A,
            plan,
            capture,
            dial: Box::new(move |p: &GroupPlace| Some(opts(p.host, &addr))),
            password: Some(zeroize::Zeroizing::new(PASSWORD.into())),
            notify: Box::new(|_| {}),
            swap_cmd_ctrl: false,
            pointer_here: Arc::new(|| false),
        },
        &tokio::runtime::Handle::current(),
    )
    .unwrap();

    let up = || running.state().members.iter().any(|(h, _, m)| *h == b && *m == Member::Up);
    assert!(until(secs(30), up).await, "{:?}", running.state().members);

    running.listen(Some(A));
    assert!(until(secs(10), || running.state().hearing == vec![b]).await, "{:?}", running.state().no_sound);
    let told = || {
        host.handle
            .status()
            .group_mail
            .iter()
            .any(|m| matches!(m.msg, GroupMsg::Listen { id: 1, at: Some(a), .. } if a == A))
    };
    assert!(until(secs(5), told).await);
    assert!(until(secs(5), || host.handle.status().group.iter().any(|s| s.sound)).await);
    assert_eq!(running.state().listener, Some(A));

    running.listen(Some(b));
    assert!(until(secs(5), || running.state().hearing.is_empty()).await);
    assert!(until(secs(5), || host.handle.status().group.iter().all(|s| !s.sound)).await);

    running.stop();
    host.handle.shutdown().await;
}
