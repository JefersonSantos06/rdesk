//! Linux on Wayland: this computer's keyboard and mouse, taken through the desktop's input
//! capture portal (GNOME 45 and later). The portal puts barriers on this computer's outer
//! edges; pushing the pointer into one activates the capture, and from then on the compositor
//! keeps the input from this computer and sends it over libei until rdesk releases it.
//!
//! At home only a push at an edge is seen: the compositor shows a program no input outside
//! an activation, so typing or moving here while another computer leads does not take the
//! lead. That is the spec's Wayland limit.

use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use ashpd::desktop::Session;
use ashpd::desktop::input_capture::{
    Activated, ActivatedBarrier, Barrier, BarrierID, BarrierPosition, Capabilities, CreateSessionOptions, InputCapture,
    ReleaseOptions, Zones,
};
use futures_util::StreamExt;
use rdesk_common::t;
use reis::ei;
use reis::event::{DeviceCapability, EiEvent};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::decode::{self, Carry, edge_at, ei_scroll, ei_scroll_discrete, evdev_button, x_locks};
use super::{Capture, Local, ScreenRect, Sink, Verdict};

/// One capture at a time on this computer.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// How long the portal has to answer [`open`].
const ASK: Duration = Duration::from_secs(2);

/// How often a disabled capture asks to be enabled again.
const RETRY: Duration = Duration::from_secs(2);

/// Before the portal gives its zones; the driver's tick corrects it.
const BEFORE_ZONES: ScreenRect = ScreenRect { x: 0, y: 0, w: 1920, h: 1080 };

/// Why this desktop cannot share its keyboard and mouse, with what went wrong.
pub fn unavailable(detail: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{detail}").context(t!(
        "this desktop does not let programs share its keyboard and mouse (it needs GNOME 45 or later, or an Xorg session)",
        "esta área de trabalho não deixa programas compartilharem o teclado e o mouse (precisa do GNOME 45 ou mais novo, ou de uma sessão Xorg)"
    ))
}

/// No zones without a portal session: the panel falls back on its own.
pub fn screens() -> Vec<ScreenRect> {
    vec![]
}

/// Checks that the portal answers and can capture a keyboard and a pointer; asks nothing yet.
pub fn open() -> Result<Box<dyn Capture>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("rdesk-portal-check".into()).spawn(move || {
        let r = pollster::block_on(async {
            let portal = InputCapture::new().await?;
            portal.supported_capabilities().await
        });
        let _ = tx.send(r);
    })?;
    match rx.recv_timeout(ASK) {
        Ok(Ok(caps)) if caps.contains(Capabilities::KEYBOARD | Capabilities::POINTER) => Ok(Box::new(Wayland::new())),
        Ok(Ok(caps)) => Err(unavailable(format!("the portal captures only {caps:?}"))),
        Ok(Err(e)) => Err(unavailable(e)),
        Err(_) => Err(unavailable("the input capture portal did not answer")),
    }
}

/// What the trait's calls ask of the capture thread.
enum Cmd {
    Warp(i32, i32),
    Release,
    Crossable(bool),
    Stop,
}

/// What the capture thread tells the trait's calls.
struct Seen {
    screens: Vec<ScreenRect>,
    locks: (bool, bool),
}

/// The capture on Wayland.
pub struct Wayland {
    seen: Arc<Mutex<Seen>>,
    running: Mutex<Option<(UnboundedSender<Cmd>, JoinHandle<()>)>>,
}

impl Wayland {
    fn new() -> Self {
        Wayland {
            seen: Arc::new(Mutex::new(Seen { screens: vec![BEFORE_ZONES], locks: (false, false) })),
            running: Mutex::new(None),
        }
    }

    fn send(&self, cmd: Cmd) {
        if let Some((tx, _)) = &*self.running.lock().unwrap() {
            let _ = tx.send(cmd);
        }
    }
}

impl Drop for Wayland {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Capture for Wayland {
    fn screens(&self) -> Vec<ScreenRect> {
        self.seen.lock().unwrap().screens.clone()
    }

    /// Returns at once: the portal may show a dialog, and the app must not wait on it. A
    /// refusal reaches the sink as [`Local::Unavailable`].
    fn start(&self, sink: Sink) -> Result<()> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            bail!(t!(
                "the keyboard and mouse are already being captured",
                "o teclado e o mouse já estão sendo capturados"
            ));
        }
        let (tx, rx) = unbounded_channel();
        let seen = self.seen.clone();
        let thread = std::thread::Builder::new().name("rdesk-capture".into()).spawn(move || run(sink, rx, &seen));
        match thread {
            Ok(thread) => {
                *self.running.lock().unwrap() = Some((tx, thread));
                Ok(())
            }
            Err(e) => {
                ACTIVE.store(false, Ordering::SeqCst);
                Err(e.into())
            }
        }
    }

    /// Only an activation takes the input; letting go releases it.
    fn grab(&self, on: bool) {
        if !on {
            self.send(Cmd::Release);
        }
    }

    /// Where the pointer shows up when the input is released.
    fn warp(&self, x: i32, y: i32) {
        self.send(Cmd::Warp(x, y));
    }

    fn locks(&self) -> (bool, bool) {
        self.seen.lock().unwrap().locks
    }

    fn stop(&self) {
        let Some((tx, thread)) = self.running.lock().unwrap().take() else { return };
        let _ = tx.send(Cmd::Stop);
        let _ = thread.join();
        ACTIVE.store(false, Ordering::SeqCst);
    }

    fn crossable(&self, on: bool) {
        self.send(Cmd::Crossable(on));
    }
}

/// The capture thread.
fn run(mut sink: Sink, mut cmds: UnboundedReceiver<Cmd>, seen: &Mutex<Seen>) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            tracing::warn!("keyboard-and-mouse capture: {e}");
            sink(Local::Unavailable);
            return;
        }
    };
    rt.block_on(async move {
        let mut crossable = true;
        let mut warp = None;
        // The person may stop while the portal's dialog is up.
        let portal = {
            let setup = Portal::open();
            tokio::pin!(setup);
            loop {
                tokio::select! {
                    r = &mut setup => break r,
                    cmd = cmds.recv() => match cmd {
                        None | Some(Cmd::Stop) => return,
                        Some(Cmd::Crossable(on)) => crossable = on,
                        Some(Cmd::Warp(x, y)) => warp = Some((x, y)),
                        Some(Cmd::Release) => {}
                    },
                }
            }
        };
        let mut portal = match portal {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("keyboard-and-mouse capture refused: {e:#}");
                sink(Local::Unavailable);
                return;
            }
        };
        seen.lock().unwrap().screens = portal.screens.clone();
        let mut state =
            State { sink, crossable, warp, away: None, carry: Carry::default(), delta: None, discrete: false };
        if !crossable && let Err(e) = portal.barriers(false).await {
            tracing::warn!("keyboard-and-mouse capture: {e:#}");
        }
        if let Err(e) = portal.serve(&mut state, &mut cmds, seen).await {
            tracing::warn!("keyboard-and-mouse capture ended: {e:#}");
            (state.sink)(Local::Unavailable);
        }
        if state.away.is_some() {
            portal.release(&mut state).await;
        }
        let _ = portal.session.close().await;
    });
}

/// The capture thread's own state.
struct State {
    sink: Sink,
    crossable: bool,
    /// Where the pointer shows up on release.
    warp: Option<(i32, i32)>,
    /// The activation that holds the input while the pointer is away.
    away: Option<u32>,
    carry: Carry,
    /// A smooth scroll in the frame being read, sent at its end unless the frame also had
    /// wheel notches.
    delta: Option<(f32, f32)>,
    discrete: bool,
}

/// A portal session with its libei connection.
struct Portal {
    /// Shared with the signal streams, which outlive borrows of the session's own state.
    portal: Arc<InputCapture>,
    session: Session<InputCapture>,
    events: reis::tokio::EiConvertEventStream,
    connection: reis::event::Connection,
    zones: Zones,
    screens: Vec<ScreenRect>,
    barriers: Vec<decode::Barrier>,
}

impl Portal {
    /// Session, zones, barriers, libei, enable: what the portal's dialog stands between.
    async fn open() -> Result<Portal> {
        let portal = Arc::new(InputCapture::new().await.context("the input capture portal")?);
        let caps = Capabilities::KEYBOARD | Capabilities::POINTER;
        let (session, _) = portal
            .create_session(None, CreateSessionOptions::default().set_capabilities(caps))
            .await
            .context("starting a portal session")?;
        let zones = portal.zones(&session, Default::default()).await?.response().context("the screens")?;
        let fd = portal.connect_to_eis(&session, Default::default()).await.context("libei")?;
        let stream = UnixStream::from(fd);
        stream.set_nonblocking(true)?;
        let context = ei::Context::new(stream)?;
        context.flush().map_err(std::io::Error::from)?;
        let (connection, events) = context
            .handshake_tokio("rdesk", ei::handshake::ContextType::Receiver)
            .await
            .map_err(|e| anyhow!("libei handshake: {e}"))?;
        let screens = regions(&zones);
        let mut p = Portal { portal, session, events, connection, zones, screens, barriers: vec![] };
        p.barriers(true).await?;
        p.portal.enable(&p.session, Default::default()).await.context("enabling the capture")?;
        Ok(p)
    }

    /// Puts barriers on the open sides, or takes them all away.
    async fn barriers(&mut self, on: bool) -> Result<()> {
        self.barriers = if on { decode::barriers(&self.screens) } else { vec![] };
        let list: Vec<Barrier> = self
            .barriers
            .iter()
            .enumerate()
            .filter_map(|(i, (_, line))| {
                let id = BarrierID::new(u32::try_from(i + 1).ok()?)?;
                Some(Barrier::new(id, BarrierPosition::new(line.0, line.1, line.2, line.3)))
            })
            .collect();
        let r = self
            .portal
            .set_pointer_barriers(&self.session, &list, self.zones.zone_set(), Default::default())
            .await?
            .response()
            .context("pointer barriers")?;
        if !r.failed_barriers().is_empty() {
            tracing::warn!("keyboard-and-mouse capture: barriers refused: {:?}", r.failed_barriers());
        }
        Ok(())
    }

    /// Gives the input back to this computer, the pointer where the group left it.
    async fn release(&self, st: &mut State) {
        let Some(id) = st.away.take() else { return };
        let at = st.warp.take().map(|(x, y)| (f64::from(x), f64::from(y)));
        let opts = ReleaseOptions::default().set_activation_id(id).set_cursor_position(at);
        if let Err(e) = self.portal.release(&self.session, opts).await {
            tracing::warn!("keyboard-and-mouse capture: release: {e}");
        }
    }

    /// Until the stop command, or an error the capture cannot carry on from.
    async fn serve(&mut self, st: &mut State, cmds: &mut UnboundedReceiver<Cmd>, seen: &Mutex<Seen>) -> Result<()> {
        let signals = self.portal.clone();
        let mut activated = signals.receive_activated().await?.boxed();
        let mut deactivated = signals.receive_deactivated().await?.boxed();
        let mut disabled = signals.receive_disabled().await?.boxed();
        let mut zones_changed = signals.receive_zones_changed().await?.boxed();
        let mut enabled = true;
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None | Some(Cmd::Stop) => return Ok(()),
                    Some(Cmd::Warp(x, y)) => st.warp = Some((x, y)),
                    Some(Cmd::Release) => self.release(st).await,
                    Some(Cmd::Crossable(on)) => {
                        st.crossable = on;
                        self.barriers(on).await?;
                    }
                },
                Some(a) = activated.next() => self.activated(st, &a).await,
                Some(_) = deactivated.next() => {
                    if st.away.take().is_some() {
                        (st.sink)(Local::Lost);
                    }
                }
                Some(_) = disabled.next() => {
                    enabled = false;
                    st.away = None;
                    (st.sink)(Local::Lost);
                }
                () = tokio::time::sleep(RETRY), if !enabled => {
                    enabled = self.portal.enable(&self.session, Default::default()).await.is_ok();
                }
                Some(_) = zones_changed.next() => {
                    self.zones = self.portal.zones(&self.session, Default::default()).await?.response()?;
                    self.screens = regions(&self.zones);
                    seen.lock().unwrap().screens = self.screens.clone();
                    self.barriers(st.crossable).await?;
                }
                ev = self.events.next() => match ev {
                    Some(Ok(ev)) => self.ei(st, ev, seen),
                    Some(Err(e)) => bail!("libei: {e}"),
                    None => bail!("libei closed"),
                },
            }
        }
    }

    /// A push at an edge: the group decides whether the pointer goes.
    async fn activated(&self, st: &mut State, a: &Activated) {
        let Some(id) = a.activation_id() else { return };
        st.away = Some(id);
        st.warp = None;
        let edge = match (a.barrier_id(), a.cursor_position()) {
            (Some(ActivatedBarrier::Barrier(b)), Some(at)) => edge_at(&self.barriers, b.get(), at),
            _ => None,
        };
        let taken =
            st.crossable && edge.is_some_and(|(side, x, y)| (st.sink)(Local::Edge { side, x, y }) == Verdict::Swallow);
        if !taken {
            self.release(st).await;
        }
    }

    fn ei(&self, st: &mut State, ev: EiEvent, seen: &Mutex<Seen>) {
        match ev {
            EiEvent::SeatAdded(s) => {
                s.seat.bind_capabilities(
                    DeviceCapability::Pointer
                        | DeviceCapability::Button
                        | DeviceCapability::Scroll
                        | DeviceCapability::Keyboard,
                );
                let _ = self.connection.flush();
            }
            EiEvent::KeyboardModifiers(m) => seen.lock().unwrap().locks = x_locks(m.locked),
            _ if st.away.is_none() => {}
            EiEvent::PointerMotion(m) => {
                let (dx, dy) = st.carry.take(f64::from(m.dx), f64::from(m.dy));
                if dx != 0 || dy != 0 {
                    (st.sink)(Local::Motion { dx, dy });
                }
            }
            EiEvent::Button(b) => {
                if let Some(ev) = evdev_button(b.button, b.state == ei::button::ButtonState::Press) {
                    (st.sink)(ev);
                }
            }
            EiEvent::ScrollDiscrete(s) => {
                st.discrete = true;
                (st.sink)(ei_scroll_discrete(s.discrete_dx, s.discrete_dy));
            }
            EiEvent::ScrollDelta(s) => st.delta = Some((s.dx, s.dy)),
            EiEvent::Frame(_) => {
                if let Some((dx, dy)) = st.delta.take()
                    && !std::mem::take(&mut st.discrete)
                {
                    (st.sink)(ei_scroll(dx, dy));
                }
                st.discrete = false;
            }
            EiEvent::KeyboardKey(k) => {
                if let Some(key) = crate::keys::from_evdev(k.key) {
                    (st.sink)(Local::Key { key, down: k.state == ei::keyboard::KeyState::Press });
                }
            }
            _ => {}
        }
    }
}

/// The zones as this computer's screens.
fn regions(zones: &Zones) -> Vec<ScreenRect> {
    zones
        .regions()
        .iter()
        .map(|r| ScreenRect { x: r.x_offset(), y: r.y_offset(), w: r.width(), h: r.height() })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_portal_it_says_why() {
        let e = format!("{:#}", unavailable("no session bus"));
        assert!(e.contains("GNOME 45"), "{e}");
        assert!(e.contains("no session bus"), "{e}");
    }
}
