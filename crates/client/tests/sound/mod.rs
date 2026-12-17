//! A host with fake capture and a group session that asks for its sound, as the Mesa's
//! listener does (shared by `group_sound` and `group_sound_denied`).

#![allow(dead_code)]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use rdesk_client::conn::{self, AudioEvent, ConnectOpts, Extensions, PasswordAnswer, UiEvent};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::{Key, MouseButton};

pub const PASSWORD: &str = "correct horse battery staple";

pub struct Host {
    _dir: tempfile::TempDir,
    pub handle: HostHandle,
    pub id: [u8; 32],
    pub addr: String,
}

/// A host listening on a free port, saved with `config` (its port filled in).
pub async fn start_host(config: impl FnOnce(u16) -> HostConfig) -> Host {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in its binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let id = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&config(port)).unwrap();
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

/// Input that goes nowhere.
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

/// A group session as the app opens one, asking for the computer's sound: what it hears of
/// the connection, and the sound events.
pub fn group_session(host: &Host) -> (conn::Handle, mpsc::Receiver<UiEvent>, mpsc::Receiver<AudioEvent>) {
    let (tx, rx) = mpsc::channel::<UiEvent>();
    let (audio_tx, audio_rx) = mpsc::channel::<AudioEvent>();
    let audio_tx = std::sync::Mutex::new(audio_tx);
    let opts = rdesk_client::input_only::connect_opts(ConnectOpts {
        name: format!("sound-test-{}", std::process::id()),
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
    let opts = ConnectOpts {
        group: true,
        audio: Some(std::sync::Arc::new(move |e| {
            let _ = audio_tx.lock().unwrap().send(e);
        })),
        extensions: Extensions { audio: true, ..opts.extensions },
        ..opts
    };
    let handle = conn::spawn(opts, move |ev| {
        if let UiEvent::PasswordNeeded { reply, .. } = &ev {
            reply.send(Some(PasswordAnswer { password: zeroize::Zeroizing::new(PASSWORD.into()), remember: false }));
        }
        let _ = tx.send(ev);
    });
    (handle, rx, audio_rx)
}

/// The first event `pick` takes within `wait` (a final error fails the test).
pub fn wait_for<T>(
    rx: &mpsc::Receiver<UiEvent>,
    wait: Duration,
    mut pick: impl FnMut(UiEvent) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + wait;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(UiEvent::Fatal(m)) => panic!("session failed: {m}"),
            Ok(ev) => {
                if let Some(t) = pick(ev) {
                    return Some(t);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
    None
}

/// The first sound event `pick` takes within `wait`.
pub fn recv_until<T>(
    rx: &mpsc::Receiver<AudioEvent>,
    wait: Duration,
    mut pick: impl FnMut(AudioEvent) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + wait;
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        match rx.recv_timeout(left) {
            Ok(ev) => {
                if let Some(t) = pick(ev) {
                    return Some(t);
                }
            }
            Err(_) => return None,
        }
    }
    None
}

/// Whether `cond` comes true within `wait`.
pub async fn until(wait: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    cond()
}
