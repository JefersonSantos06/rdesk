//! A keyboard-and-mouse group run by the app's driver, against a real host in this process:
//! the pointer crosses onto it and back, and Parar ends the group there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rdesk_client::conn::{ConnectOpts, Extensions};
use rdesk_client::extend::capture::{Capture, Fake, FakeCall};
use rdesk_client::extend::coordinator::{Local, Verdict, Where};
use rdesk_client::extend::driver::{self, Member, Setup};
use rdesk_client::extend::geometry::{ScreenRect, Side};
use rdesk_common::config::{AuthPref, HostConfig, HostEntry, NetworkConfig, TransportTuning};
use rdesk_host::{HostHandle, HostState, Reporter, RunOpts};
use rdesk_proto::{GroupMsg, GroupPlace, GroupPlan, Key, MouseButton};

const PASSWORD: &str = "correct horse battery staple";
const A: [u8; 32] = [7; 32];

#[derive(Default)]
struct Remembers {
    at: Option<(i32, i32)>,
}

/// Where host B last put its pointer.
static B_AT: Mutex<Option<(i32, i32)>> = Mutex::new(None);

impl rdesk_host::input::Backend for Remembers {
    fn key(&mut self, _: Key, _: bool) -> anyhow::Result<()> {
        Ok(())
    }
    fn mouse_abs(&mut self, x: i32, y: i32) -> anyhow::Result<()> {
        self.at = Some((x, y));
        *B_AT.lock().unwrap() = Some((x, y));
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

async fn until(wait: Duration, mut ok: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        if ok() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    ok()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_group_crosses_to_a_real_host_and_back() {
    // Host B: the fake capture's two screens (1280×720 and 800×600 at its right).
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: the only test in this binary; set before any thread reads the environment.
    unsafe { std::env::set_var("RDESK_CONFIG_DIR", dir.path()) };
    let b = rdesk_host::admin::ensure_initialized().unwrap();
    rdesk_host::admin::set_password(PASSWORD).unwrap();
    let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    rdesk_host::admin::save_config(&HostConfig { port, ..Default::default() }).unwrap();
    rdesk_host::input::set_input_backend(|| Box::<Remembers>::default(), Default::default());
    let host = HostHandle::start(
        RunOpts { fake_capture: true, fake_input: false, ..Default::default() },
        &tokio::runtime::Handle::current(),
        Reporter::silent(),
    );
    assert!(until(Duration::from_secs(5), || matches!(host.status().state, HostState::Listening(_))).await);
    let addr = format!("127.0.0.1:{port}");

    let plan = GroupPlan {
        id: 1,
        owner: None,
        members: vec![
            GroupPlace { host: A, name: "Mac".into(), x: 0, y: 0, w: 1920, h: 1080 },
            // Its two screens side by side: 1280×720 and 800×600.
            GroupPlace { host: b, name: "Casa".into(), x: 1920, y: 0, w: 2080, h: 720 },
        ],
    };
    let fake = Arc::new(Fake::new(vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]));
    // What the host here says: another computer of the group drives this one's pointer.
    let driven = Arc::new(AtomicBool::new(false));
    let setup = |capture: Result<Arc<dyn Capture>, String>| {
        let addr = addr.clone();
        let driven = driven.clone();
        Setup {
            pointer_here: Arc::new(move || driven.load(Ordering::SeqCst)),
            me: A,
            plan: plan.clone(),
            capture,
            dial: Box::new(move |p: &GroupPlace| Some(opts(p.host, &addr))),
            password: Some(zeroize::Zeroizing::new(PASSWORD.into())),
            notify: Box::new(|_| {}),
            swap_cmd_ctrl: false,
        }
    };
    let running = driver::start(setup(Ok(fake.clone())), &tokio::runtime::Handle::current()).unwrap();

    // the_capture_hears_which_sides_have_a_computer_beyond: B is at the right.
    assert!(until(Duration::from_secs(5), || fake.calls().contains(&FakeCall::Sides(vec![Side::Right]))).await);

    // B joins, and hears the group.
    let up = || running.state().members.iter().any(|(h, _, m)| *h == b && *m == Member::Up);
    assert!(until(Duration::from_secs(30), up).await, "{:?}", running.state().members);
    let heard = |msg: &GroupMsg| host.status().group_mail.iter().any(|m| m.msg == *msg);
    assert!(until(Duration::from_secs(5), || heard(&GroupMsg::Start(plan.clone()))).await);

    // Across the right edge, once B's screens are known.
    assert!(
        until(Duration::from_secs(5), || fake.push(Local::Edge { side: Side::Right, x: 1919, y: 540 })
            == Verdict::Swallow)
        .await
    );
    assert_eq!(running.state().at, Where::At(b));
    assert!(until(Duration::from_secs(2), || fake.calls().last() == Some(&FakeCall::Grab(true))).await);
    assert!(running.state().leading);
    // the_host_says_when_the_group_pointer_is_here
    assert!(until(Duration::from_secs(5), || host.status().group_pointer_here).await);

    // Left on B, past its left edge: back here where it crossed, at the same height.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.push(Local::Motion { dx: -40, dy: 0 }), Verdict::Swallow);
    let back = || fake.calls().ends_with(&[FakeCall::Warp(1919, 540), FakeCall::Grab(false)]);
    assert!(until(Duration::from_secs(5), back).await, "{:?}", fake.calls());
    assert_eq!(running.state().at, Where::Home);
    assert!(until(Duration::from_secs(5), || !host.status().group_pointer_here).await);

    // a_pointer_driven_here_never_crosses_its_edges: the same push that crossed, while the
    // host says another computer drives this pointer, stays here.
    driven.store(true, Ordering::SeqCst);
    assert_eq!(fake.push(Local::Edge { side: Side::Right, x: 1919, y: 540 }), Verdict::Pass);
    assert_eq!(running.state().at, Where::Home);
    driven.store(false, Ordering::SeqCst);

    // this_computers_new_screens_reach_the_group: a screen twice as tall here; half-way down
    // it is half-way down B (with the old screen it would be B's bottom row).
    fake.set_screens(vec![ScreenRect { x: 0, y: 0, w: 1920, h: 2160 }]);
    tokio::time::sleep(Duration::from_millis(2500)).await;
    *B_AT.lock().unwrap() = None;
    assert_eq!(fake.push(Local::Edge { side: Side::Right, x: 1919, y: 1080 }), Verdict::Swallow);
    let entered = || B_AT.lock().unwrap().is_some_and(|(_, y)| y == 360);
    assert!(until(Duration::from_secs(5), entered).await, "{:?}", B_AT.lock().unwrap());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.push(Local::Motion { dx: -40, dy: 0 }), Verdict::Swallow);
    let back = || fake.calls().ends_with(&[FakeCall::Warp(1919, 1080), FakeCall::Grab(false)]);
    assert!(until(Duration::from_secs(5), back).await, "{:?}", fake.calls());

    // Parar: B hears it, and its session ends.
    running.stop();
    assert!(
        until(Duration::from_secs(5), || host.status().group_mail.last().map(|m| &m.msg)
            == Some(&GroupMsg::Stop { id: 1 }))
        .await
    );
    assert!(until(Duration::from_secs(5), || host.status().group.is_empty()).await);

    // a_computer_whose_capture_will_not_start_only_receives: it still joins and carries the
    // mail (another group's capture not yet let go, a Mac tap refused).
    let before = host.status().group_mail.len();
    let running = driver::start(setup(Ok(Arc::new(Refuses))), &tokio::runtime::Handle::current()).unwrap();
    assert!(until(Duration::from_secs(30), || host.status().group_mail.len() > before).await);
    // The Start comes first; who listens (nobody) follows it.
    assert_eq!(host.status().group_mail[before].msg, GroupMsg::Start(plan.clone()));
    assert!(!running.state().leading);
    running.quit();
    host.shutdown().await;
}

/// A capture that will not start.
struct Refuses;

impl Capture for Refuses {
    fn screens(&self) -> Vec<ScreenRect> {
        vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]
    }
    fn start(&self, _: rdesk_client::extend::capture::Sink) -> anyhow::Result<()> {
        Err(anyhow::anyhow!("the keyboard and mouse are already being captured"))
    }
    fn grab(&self, _: bool) {}
    fn warp(&self, _: i32, _: i32) {}
    fn locks(&self) -> (bool, bool) {
        (false, false)
    }
    fn stop(&self) {}
}
