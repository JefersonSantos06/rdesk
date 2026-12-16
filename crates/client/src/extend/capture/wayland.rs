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
    Activated, ActivatedBarrier, Barrier, BarrierID, BarrierPosition, Capabilities, CreateSessionOptions, Deactivated,
    Disabled, InputCapture, ReleaseOptions, Zones, ZonesChanged,
};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use rdesk_common::t;
use reis::ei;
use reis::event::{DeviceCapability, EiEvent};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::decode::{self, Carry, edge_at, ei_scroll, ei_scroll_discrete, evdev_button, x_locks};
use super::{Capture, Local, ScreenRect, Sink, Verdict};
use crate::extend::geometry::Side;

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
    Sides(Vec<Side>),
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

    /// Barriers go only on these sides: a push anywhere else stays an ordinary push (GNOME's
    /// top bar, hot corner and dock keep working).
    fn sides(&self, sides: Vec<Side>) {
        self.send(Cmd::Sides(sides));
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
        let mut sides = vec![];
        // The person may stop while the portal's dialog is up; the sides that come meanwhile
        // are kept for when the session is there.
        let opened = {
            let setup = Portal::open();
            tokio::pin!(setup);
            loop {
                tokio::select! {
                    r = &mut setup => break r,
                    cmd = cmds.recv() => match cmd {
                        None | Some(Cmd::Stop) => return,
                        Some(Cmd::Sides(s)) => sides = s,
                        Some(Cmd::Warp(..) | Cmd::Release) => {}
                    },
                }
            }
        };
        let mut portal = match opened {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("keyboard-and-mouse capture refused: {e:#}");
                sink(Local::Unavailable);
                return;
            }
        };
        seen.lock().unwrap().screens = portal.screens.clone();
        let mut st = State {
            sink,
            sides,
            warp: None,
            away: None,
            last: None,
            carry: Carry::default(),
            delta: None,
            discrete: false,
        };
        // Barriers can only be set while the session is not enabled (GNOME 46 refuses them
        // after), so they go first.
        let proxy = portal.portal.clone();
        let served = match Signals::of(&proxy).await {
            Ok(mut signals) => match portal.arm(&st.sides).await {
                Ok(()) => portal.serve(&mut st, &mut signals, &mut cmds, seen).await,
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        };
        if st.away.is_some() {
            portal.release(&mut st).await;
        }
        if let Err(e) = served {
            tracing::warn!("keyboard-and-mouse capture ended: {e:#}");
            (st.sink)(Local::Unavailable);
        }
        let _ = portal.session.close().await;
    });
}

/// The capture thread's own state.
struct State {
    sink: Sink,
    /// Where the barriers go.
    sides: Vec<Side>,
    /// Where the pointer shows up on release.
    warp: Option<(i32, i32)>,
    /// The activation that holds the input while the pointer is away.
    away: Option<u32>,
    /// The last activation, kept to let go of it if the compositor still sends input after
    /// rdesk thought it ended.
    last: Option<u32>,
    carry: Carry,
    /// The smooth scroll of the frame being read, sent at its end unless the frame also had
    /// wheel notches.
    delta: Option<(f32, f32)>,
    discrete: bool,
}

/// The portal's signals, subscribed before the session is enabled so none is missed.
struct Signals<'a> {
    activated: BoxStream<'a, Activated>,
    deactivated: BoxStream<'a, Deactivated>,
    disabled: BoxStream<'a, Disabled>,
    zones_changed: BoxStream<'a, ZonesChanged>,
}

impl<'a> Signals<'a> {
    async fn of(portal: &'a InputCapture) -> Result<Signals<'a>> {
        Ok(Signals {
            activated: portal.receive_activated().await?.boxed(),
            deactivated: portal.receive_deactivated().await?.boxed(),
            disabled: portal.receive_disabled().await?.boxed(),
            zones_changed: portal.receive_zones_changed().await?.boxed(),
        })
    }
}

/// A portal session with its libei connection.
struct Portal {
    /// Shared with the signal streams, which borrow it.
    portal: Arc<InputCapture>,
    session: Session<InputCapture>,
    events: reis::tokio::EiConvertEventStream,
    connection: reis::event::Connection,
    zones: Zones,
    screens: Vec<ScreenRect>,
    barriers: Vec<decode::Barrier>,
}

impl Portal {
    /// Session, zones, libei and the signals: what the portal's dialog stands between. A
    /// session that fails after it was made is closed.
    async fn open() -> Result<Portal> {
        let portal = Arc::new(InputCapture::new().await.context("the input capture portal")?);
        let caps = Capabilities::KEYBOARD | Capabilities::POINTER;
        let (session, _) = portal
            .create_session(None, CreateSessionOptions::default().set_capabilities(caps))
            .await
            .context("starting a portal session")?;
        match connect(&portal, &session).await {
            Ok((events, connection, zones)) => {
                let screens = regions(&zones);
                Ok(Portal { portal, session, events, connection, zones, screens, barriers: vec![] })
            }
            Err(e) => {
                let _ = session.close().await;
                Err(e)
            }
        }
    }

    /// Barriers on the sides with a computer beyond, then the capture enabled.
    async fn arm(&mut self, sides: &[Side]) -> Result<()> {
        self.barriers = decode::barriers(&self.screens).into_iter().filter(|(s, _)| sides.contains(s)).collect();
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
        self.portal.enable(&self.session, Default::default()).await.context("enabling the capture")?;
        Ok(())
    }

    /// New barriers on a session that may be enabled: disabled first (GNOME takes barriers
    /// only then), armed again. False when it could not be enabled again.
    async fn rearm(&mut self, st: &mut State) -> bool {
        if st.away.is_some() {
            self.release(st).await;
        }
        let _ = self.portal.disable(&self.session, Default::default()).await;
        match self.arm(&st.sides).await {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("keyboard-and-mouse capture: {e:#}");
                false
            }
        }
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
    async fn serve(
        &mut self,
        st: &mut State,
        sig: &mut Signals<'_>,
        cmds: &mut UnboundedReceiver<Cmd>,
        seen: &Mutex<Seen>,
    ) -> Result<()> {
        let mut enabled = true;
        loop {
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None | Some(Cmd::Stop) => return Ok(()),
                    Some(Cmd::Warp(x, y)) => st.warp = Some((x, y)),
                    Some(Cmd::Release) => self.release(st).await,
                    Some(Cmd::Sides(sides)) => {
                        if sides != st.sides {
                            st.sides = sides;
                            enabled = self.rearm(st).await;
                        }
                    }
                },
                Some(a) = sig.activated.next() => self.activated(st, &a).await,
                Some(d) = sig.deactivated.next() => {
                    // Only the activation that holds the input: a late one for an older
                    // activation must not leave the compositor holding it unseen.
                    if st.away.is_some() && d.activation_id().is_none_or(|id| Some(id) == st.away) {
                        st.away = None;
                        (st.sink)(Local::Lost);
                    }
                }
                Some(_) = sig.disabled.next() => {
                    enabled = false;
                    if st.away.take().is_some() {
                        (st.sink)(Local::Lost);
                    }
                }
                () = tokio::time::sleep(RETRY), if !enabled => {
                    enabled = self.portal.enable(&self.session, Default::default()).await.is_ok();
                }
                Some(_) = sig.zones_changed.next() => {
                    // GNOME disables the session when the monitors change, and says only this.
                    self.zones = self.portal.zones(&self.session, Default::default()).await?.response()?;
                    self.screens = regions(&self.zones);
                    seen.lock().unwrap().screens = self.screens.clone();
                    enabled = self.rearm(st).await;
                }
                ev = self.events.next() => match ev {
                    Some(Ok(ev)) => self.ei(st, ev, seen).await,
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
        st.last = Some(id);
        st.warp = None;
        let edge = match (a.barrier_id(), a.cursor_position()) {
            (Some(ActivatedBarrier::Barrier(b)), Some(at)) => edge_at(&self.barriers, b.get(), at),
            _ => None,
        };
        let taken = edge.is_some_and(|(side, x, y)| (st.sink)(Local::Edge { side, x, y }) == Verdict::Swallow);
        if !taken {
            self.release(st).await;
        }
    }

    async fn ei(&self, st: &mut State, ev: EiEvent, seen: &Mutex<Seen>) {
        let input = matches!(
            ev,
            EiEvent::PointerMotion(_)
                | EiEvent::Button(_)
                | EiEvent::ScrollDiscrete(_)
                | EiEvent::ScrollDelta(_)
                | EiEvent::KeyboardKey(_)
        );
        if input && st.away.is_none() {
            // Input comes only while an activation holds it: one rdesk lost track of. Let go
            // of it, or this computer's keyboard and mouse stay with the compositor.
            if let Some(id) = st.last.take() {
                st.away = Some(id);
                self.release(st).await;
            }
            return;
        }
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
            EiEvent::ScrollDelta(s) => {
                let (dx, dy) = st.delta.unwrap_or_default();
                st.delta = Some((dx + s.dx, dy + s.dy));
            }
            EiEvent::Frame(_) => {
                if let Some((dx, dy)) = st.delta.take()
                    && !st.discrete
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

/// Zones and libei for a session just made.
async fn connect(
    portal: &InputCapture,
    session: &Session<InputCapture>,
) -> Result<(reis::tokio::EiConvertEventStream, reis::event::Connection, Zones)> {
    let zones = portal.zones(session, Default::default()).await?.response().context("the screens")?;
    let fd = portal.connect_to_eis(session, Default::default()).await.context("libei")?;
    let stream = UnixStream::from(fd);
    stream.set_nonblocking(true)?;
    let context = ei::Context::new(stream)?;
    context.flush().map_err(std::io::Error::from)?;
    let (connection, events) = context
        .handshake_tokio("rdesk", ei::handshake::ContextType::Receiver)
        .await
        .map_err(|e| anyhow!("libei handshake: {e}"))?;
    Ok((events, connection, zones))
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
