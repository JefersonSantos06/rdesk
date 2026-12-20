//! Input injection on a dedicated thread.
//!
//! * Windows: `SendInput` with scan codes (layout-independent) and absolute
//!   coordinates over the whole virtual desktop.
//! * macOS / Linux X11: `enigo` with raw key codes from [`crate::keymap`].
//! * One the program around the host brings ([`set_input_backend`]: the phone app's
//!   accessibility service on Android).
//! * `RDESK_FAKE_INPUT=1`: log only (tests, headless machines).
//!
//! The thread remembers which keys and buttons are held so they can all be
//! released when a session ends: a lost key-up must never leave Ctrl stuck.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::Result;
use rdesk_common::tf;
use rdesk_proto::{InputEvent, Key, MouseButton, NavAction, Side, TouchPoint};
use tokio::sync::broadcast;

use crate::capture::InputRect;
use crate::elevation;

/// At most one "your input is being blocked" notice per this interval.
const NOTICE_EVERY: Duration = Duration::from_secs(10);

/// Who sent an input event: each session holds its own keys and buttons, and letting go of
/// everything ([`InputEvent::ReleaseAll`], the session's end) lets go of its own only.
pub type Owner = u64;
/// The computer's one session (and everything that is not a group session).
pub const NORMAL: Owner = 0;

pub enum InputCmd {
    /// Map normalized coordinates onto this rectangle from now on.
    Monitor(InputRect),
    /// Every screen of this computer, in the coordinates of [`Backend::mouse_abs`]: where a
    /// pointer moved by an offset ([`InputEvent::MouseMoveBy`]) may go.
    Screens(Vec<InputRect>),
    Event(Owner, InputEvent),
    /// A group session's pointer comes onto this computer at this point (kept on the screens).
    EnterAt(Owner, i32, i32),
    /// Whether moves by an offset are kept on the screens here, so edge pushes are reported
    /// (not where the system moves the pointer itself: [`Backend::moves_itself`]).
    Exact(tokio::sync::oneshot::Sender<bool>),
    /// Where the pointer is on the current monitor (see [`Pointer`]).
    Pointer(tokio::sync::oneshot::Sender<Pointer>),
    /// Block the computer's own keyboard and mouse (Windows, with administrator rights), or
    /// let them through again. Injected input still works; Ctrl+Alt+Del at the computer
    /// unblocks.
    BlockLocal(bool, tokio::sync::oneshot::Sender<Result<()>>),
    /// A phone's system button ([`Backend::nav`]).
    Nav(NavAction),
    /// The fingers on a phone's screen now ([`Backend::touch`]).
    Touch(Vec<TouchPoint>),
    /// Caps Lock and Num Lock as they are on the client's keyboard: each pressed here if this
    /// computer's differs (`num: None`: left alone) ([`rdesk_proto::ExtClient::Locks`]).
    Locks {
        caps: bool,
        num: Option<bool>,
    },
}

/// The pointer on the current monitor, normalized like input (0..=65535 per axis);
/// `visible` is false when it is outside that monitor or cannot be known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pointer {
    pub x: u16,
    pub y: u16,
    pub visible: bool,
}

impl Pointer {
    pub const UNKNOWN: Pointer = Pointer { x: 0, y: 0, visible: false };
}

/// A session's pointer, moved by an offset, was pushed past an edge of the screens and
/// stays at (`x`, `y`).
#[derive(Debug, Clone, PartialEq)]
pub struct EdgePush {
    pub owner: Owner,
    pub side: Side,
    pub x: i32,
    pub y: i32,
}

#[derive(Clone)]
pub struct Injector {
    tx: mpsc::Sender<InputCmd>,
    problems: broadcast::Sender<String>,
    edges: broadcast::Sender<EdgePush>,
}

impl Injector {
    pub fn spawn(fake: bool) -> Self {
        // Only a non-elevated Windows host can be locked out by an elevated window (UIPI).
        let watch_uipi = cfg!(windows) && !fake && !elevation::is_elevated();
        Self::spawn_with(move || make_backend(fake), watch_uipi)
    }

    fn spawn_with(make: impl FnOnce() -> Box<dyn Backend> + Send + 'static, watch_uipi: bool) -> Self {
        let (tx, rx) = mpsc::channel::<InputCmd>();
        let (problems, _) = broadcast::channel(8);
        let (edges, _) = broadcast::channel(64);
        let mut reporter = Reporter { tx: problems.clone(), last: None };
        let edges_tx = edges.clone();
        std::thread::Builder::new()
            .name("rdesk-input".into())
            .spawn(move || {
                let mut backend = make();
                let mut state = State { edges: Some(edges_tx), ..Default::default() };
                while let Ok(cmd) = rx.recv() {
                    // Started by the service: type into the sign-in, lock and UAC screens too.
                    #[cfg(windows)]
                    crate::win::desktop::follow_input_desktop();
                    let blocked_by =
                        if watch_uipi && is_press(&cmd) { elevation::foreground_blocks_input() } else { None };
                    match state.handle(backend.as_mut(), cmd) {
                        // SendInput may "succeed" while UIPI silently drops the event.
                        Ok(()) => {
                            if let Some(app) = blocked_by {
                                reporter.report(elevation::blocked_message(Some(&app)), None);
                            }
                        }
                        Err(e) => {
                            let msg = match (&blocked_by, watch_uipi) {
                                (Some(app), _) => elevation::blocked_message(Some(app)),
                                (None, true) => elevation::blocked_message(None),
                                (None, false) => tf!(
                                    "Remote input failed on the host: {e:#}",
                                    "A entrada remota falhou no host: {e:#}"
                                ),
                            };
                            reporter.report(msg, Some(&e));
                        }
                    }
                }
                state.release_all(backend.as_mut());
            })
            .expect("spawn input thread");
        Self { tx, problems, edges }
    }

    pub fn send(&self, cmd: InputCmd) {
        let _ = self.tx.send(cmd);
    }

    pub fn event(&self, ev: InputEvent) {
        self.event_from(NORMAL, ev);
    }

    pub fn event_from(&self, owner: Owner, ev: InputEvent) {
        self.send(InputCmd::Event(owner, ev));
    }

    /// Where the pointer is now (see [`Pointer`]).
    pub async fn pointer(&self) -> Pointer {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send(InputCmd::Pointer(tx));
        rx.await.unwrap_or(Pointer::UNKNOWN)
    }

    /// Put the pointer where a group session's pointer comes onto this computer.
    pub fn enter_at(&self, owner: Owner, x: i32, y: i32) {
        self.send(InputCmd::EnterAt(owner, x, y));
    }

    /// Whether edge pushes are reported here ([`InputCmd::Exact`]).
    pub async fn edges_exact(&self) -> bool {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.send(InputCmd::Exact(tx));
        rx.await.unwrap_or(false)
    }

    /// Every session's edge pushes (each picks its own by [`EdgePush::owner`]).
    pub fn subscribe_edges(&self) -> broadcast::Receiver<EdgePush> {
        self.edges.subscribe()
    }

    /// Human-readable problems worth telling the remote user (rate-limited).
    pub fn subscribe(&self) -> broadcast::Receiver<String> {
        self.problems.subscribe()
    }
}

/// A click, key press or typed text: the moments the user expects something to happen.
fn is_press(cmd: &InputCmd) -> bool {
    matches!(
        cmd,
        InputCmd::Event(
            _,
            InputEvent::MouseButton { down: true, .. } | InputEvent::Key { down: true, .. } | InputEvent::Text { .. }
        )
    )
}

struct Reporter {
    tx: broadcast::Sender<String>,
    last: Option<Instant>,
}

impl Reporter {
    fn report(&mut self, msg: String, err: Option<&anyhow::Error>) {
        if self.last.is_some_and(|t| t.elapsed() < NOTICE_EVERY) {
            if let Some(e) = err {
                tracing::debug!("input injection failed: {e:#}");
            }
            return;
        }
        self.last = Some(Instant::now());
        match err {
            Some(e) => tracing::warn!("input injection failed: {e:#}"),
            None => tracing::warn!("{msg}"),
        }
        // Nobody listening (no session) is fine.
        let _ = self.tx.send(msg);
    }
}

/// Makes the input backend (on the input thread).
type MakeBackend = fn() -> Box<dyn Backend>;

static BACKEND: OnceLock<(MakeBackend, Caps)> = OnceLock::new();

/// What a backend brought by [`set_input_backend`] can do beyond a computer's.
#[derive(Debug, Clone, Copy, Default)]
pub struct Caps {
    /// A phone's system buttons ([`Backend::nav`]).
    pub nav: bool,
    /// It wants typed characters as text ([`rdesk_proto::Feature::TextKeys`]).
    pub text_keys: bool,
    /// Several fingers at once ([`Backend::touch`]).
    pub multitouch: bool,
}

/// Inject input through the program the host runs in (the phone app) instead of this system's
/// own way. Set once, before the host starts; `make` runs on the input thread.
pub fn set_input_backend(make: MakeBackend, caps: Caps) {
    let _ = BACKEND.set((make, caps));
}

/// What the input in use can do beyond a computer's.
pub fn caps() -> Caps {
    BACKEND.get().map(|b| b.1).unwrap_or_default()
}

/// This system moves the pointer by an offset itself (a Wayland session: the portal).
fn platform_moves_itself() -> bool {
    #[cfg(all(desktop, target_os = "linux"))]
    {
        crate::wayland::active()
    }
    #[cfg(not(all(desktop, target_os = "linux")))]
    {
        false
    }
}

fn make_backend(fake: bool) -> Box<dyn Backend> {
    if fake {
        return Box::new(LogBackend);
    }
    if let Some((make, _)) = BACKEND.get() {
        return make();
    }
    match platform_backend() {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("input injection unavailable for now ({e:#}); trying again when input comes");
            Box::new(Retrying::new(platform_backend, e, RETRY_EVERY).moving_itself(platform_moves_itself()))
        }
    }
}

/// How often [`Retrying`] tries again.
const RETRY_EVERY: Duration = Duration::from_secs(2);

/// A backend that could not start yet: a host started with the computer, before the desktop
/// it drives (X11 on a Raspberry Pi whose user services start at boot), would otherwise ignore
/// input until restarted. It tries again when input comes, at most every `every`; until then
/// input fails with the reason, which the session hears about.
struct Retrying {
    make: fn() -> Result<Box<dyn Backend>>,
    inner: Option<Box<dyn Backend>>,
    last_try: Instant,
    every: Duration,
    why: String,
    /// What [`Backend::moves_itself`] answers until the backend has started.
    moves_itself: bool,
}

impl Retrying {
    fn new(make: fn() -> Result<Box<dyn Backend>>, first: anyhow::Error, every: Duration) -> Self {
        Self { make, inner: None, last_try: Instant::now(), every, why: format!("{first:#}"), moves_itself: false }
    }

    /// The backend it waits for moves the pointer by itself (as the system says).
    fn moving_itself(mut self, on: bool) -> Self {
        self.moves_itself = on;
        self
    }

    fn get(&mut self) -> Result<&mut dyn Backend> {
        if self.inner.is_none() && self.last_try.elapsed() >= self.every {
            self.last_try = Instant::now();
            match (self.make)() {
                Ok(b) => {
                    tracing::info!("input injection ready");
                    self.inner = Some(b);
                }
                Err(e) => {
                    tracing::debug!("input injection still unavailable: {e:#}");
                    self.why = format!("{e:#}");
                }
            }
        }
        match self.inner.as_deref_mut() {
            Some(b) => Ok(b),
            None => Err(anyhow::anyhow!("keyboard and mouse are not available yet ({})", self.why)),
        }
    }
}

impl Backend for Retrying {
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        self.get()?.key(key, down)
    }
    fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
        self.get()?.mouse_abs(x, y)
    }
    fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
        self.get()?.button(b, down)
    }
    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        self.get()?.scroll(dx, dy)
    }
    fn text(&mut self, s: &str) -> Result<()> {
        self.get()?.text(s)
    }
    fn secure_attention(&mut self) -> Result<bool> {
        self.get()?.secure_attention()
    }
    fn pointer(&mut self) -> Option<(i32, i32)> {
        self.get().ok()?.pointer()
    }
    fn block_local(&mut self, on: bool) -> Result<()> {
        self.get()?.block_local(on)
    }
    fn nav(&mut self, action: NavAction) -> Result<()> {
        self.get()?.nav(action)
    }
    fn touch(&mut self, fingers: &[(u8, i32, i32)]) -> Result<()> {
        self.get()?.touch(fingers)
    }
    fn mouse_rel(&mut self, dx: i32, dy: i32) -> Result<bool> {
        self.get()?.mouse_rel(dx, dy)
    }
    fn moves_itself(&mut self) -> bool {
        // Not started just to be asked: until it is, the system says.
        match self.inner.as_deref_mut() {
            Some(b) => b.moves_itself(),
            None => self.moves_itself,
        }
    }
    fn caps_lock(&mut self) -> Option<bool> {
        self.get().ok()?.caps_lock()
    }
    fn num_lock(&mut self) -> Option<bool> {
        self.get().ok()?.num_lock()
    }
}

pub trait Backend {
    fn key(&mut self, key: Key, down: bool) -> Result<()>;
    fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()>;
    fn button(&mut self, b: MouseButton, down: bool) -> Result<()>;
    /// Whole notches; positive = up / right.
    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()>;
    fn text(&mut self, s: &str) -> Result<()>;
    /// Ctrl+Alt+Del, which no injected key press makes. True if the backend sent the
    /// real one; false to inject the keys as they come.
    fn secure_attention(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// The pointer in the same absolute coordinates as [`Backend::mouse_abs`], if known.
    fn pointer(&mut self) -> Option<(i32, i32)> {
        None
    }
    /// Move the pointer by an offset itself (true), where the system has its own way that
    /// works without knowing where the pointer is (Wayland's portal). False: the input thread
    /// does it with [`Backend::pointer`] and [`Backend::mouse_abs`], kept on the screens.
    fn mouse_rel(&mut self, _dx: i32, _dy: i32) -> Result<bool> {
        Ok(false)
    }
    /// The system moves the pointer by an offset itself ([`Backend::mouse_rel`] answers
    /// `true`), so where it ends up is not known here.
    fn moves_itself(&mut self) -> bool {
        false
    }
    /// Block (or unblock) the local keyboard and mouse.
    fn block_local(&mut self, _on: bool) -> Result<()> {
        Err(anyhow::anyhow!("blocking the keyboard and mouse works on Windows computers only"))
    }
    /// A phone's system button or action.
    fn nav(&mut self, _action: NavAction) -> Result<()> {
        Err(anyhow::anyhow!("only phones have system buttons"))
    }
    /// The fingers on the screen now, by id, in the same coordinates as [`Backend::mouse_abs`]
    /// (empty: all lifted).
    fn touch(&mut self, _fingers: &[(u8, i32, i32)]) -> Result<()> {
        Err(anyhow::anyhow!("only phones take several fingers"))
    }
    /// Whether Caps Lock is on here, if this backend can tell.
    fn caps_lock(&mut self) -> Option<bool> {
        None
    }
    /// Whether Num Lock is on here, if this backend can tell.
    fn num_lock(&mut self) -> Option<bool> {
        None
    }
}

/// Whether this computer's input can tell (and so match) its Caps Lock and Num Lock
/// ([`rdesk_proto::Feature::LockKeys`]): Windows and X11. Not a phone's, Wayland's (the portal
/// does not say) or a Mac's (a pressed Caps Lock does not turn the light on there).
pub fn locks_supported() -> bool {
    #[cfg(all(desktop, target_os = "linux"))]
    let here = !crate::wayland::active();
    #[cfg(not(all(desktop, target_os = "linux")))]
    let here = cfg!(windows);
    BACKEND.get().is_none() && here
}

#[derive(Default)]
struct State {
    rect: Option<InputRect>,
    /// Every screen, for moves by an offset ([`InputCmd::Screens`]).
    screens: Vec<InputRect>,
    /// Where the last move by an offset put the pointer, and when: the next one starts from
    /// there while they keep coming (the system may not have moved it yet when asked, and
    /// every move would lose some), and from where the pointer is after a pause.
    moved_to: Option<((i32, i32), Instant)>,
    /// What each session holds down.
    held: BTreeMap<Owner, Held>,
    scroll_acc: (f32, f32),
    /// Where edge pushes go ([`Injector::subscribe_edges`]).
    edges: Option<broadcast::Sender<EdgePush>>,
}

#[derive(Default)]
struct Held {
    keys: BTreeSet<Key>,
    buttons: Vec<MouseButton>,
}

/// Moves by an offset this close together start from where the last one put the pointer.
const MOVES_TOGETHER: Duration = Duration::from_millis(250);

impl State {
    fn handle(&mut self, b: &mut dyn Backend, cmd: InputCmd) -> Result<()> {
        match cmd {
            InputCmd::Monitor(r) => self.rect = Some(r),
            InputCmd::Screens(list) => self.screens = list,
            InputCmd::BlockLocal(on, reply) => {
                let _ = reply.send(b.block_local(on));
            }
            InputCmd::Nav(a) => b.nav(a)?,
            InputCmd::Locks { caps, num } => {
                let now = b.caps_lock();
                self.match_lock(b, Key::CapsLock, Some(caps), now)?;
                let now = b.num_lock();
                self.match_lock(b, Key::NumLock, num, now)?;
            }
            InputCmd::Touch(points) => {
                if let Some(r) = self.rect {
                    let fingers: Vec<(u8, i32, i32)> = points
                        .iter()
                        .take(TouchPoint::MAX)
                        .map(|p| {
                            let (x, y) = map_point(r, p.x, p.y);
                            (p.id, x, y)
                        })
                        .collect();
                    b.touch(&fingers)?;
                }
            }
            InputCmd::Pointer(reply) => {
                let p = match (self.rect, b.pointer()) {
                    (Some(r), Some((x, y))) => unmap_point(r, x, y),
                    _ => Pointer::UNKNOWN,
                };
                let _ = reply.send(p);
            }
            InputCmd::EnterAt(_, x, y) => {
                let at = keep_on_screens(&self.all_screens(), (x, y), (x, y));
                b.mouse_abs(at.0, at.1)?;
                self.moved_to = Some((at, Instant::now()));
            }
            InputCmd::Exact(reply) => {
                let _ = reply.send(!b.moves_itself());
            }
            InputCmd::Event(owner, ev) => match ev {
                InputEvent::MouseMove { x, y } => {
                    if let Some(r) = self.rect {
                        let (px, py) = map_point(r, x, y);
                        b.mouse_abs(px, py)?;
                    }
                    self.moved_to = None;
                }
                InputEvent::MouseMoveBy { dx, dy } => self.move_by(b, owner, dx.into(), dy.into())?,
                InputEvent::MouseButton { button, down } => {
                    let held = self.held.entry(owner).or_default();
                    if down {
                        if !held.buttons.contains(&button) {
                            held.buttons.push(button);
                        }
                    } else {
                        held.buttons.retain(|&x| x != button);
                        if self.button_held(button) {
                            return Ok(());
                        }
                    }
                    b.button(button, down)?;
                }
                InputEvent::Scroll { dx, dy } => {
                    self.scroll_acc.0 += dx.clamp(-50.0, 50.0);
                    self.scroll_acc.1 += dy.clamp(-50.0, 50.0);
                    let (ix, iy) = (self.scroll_acc.0.trunc(), self.scroll_acc.1.trunc());
                    if ix != 0.0 || iy != 0.0 {
                        self.scroll_acc.0 -= ix;
                        self.scroll_acc.1 -= iy;
                        b.scroll(ix as i32, iy as i32)?;
                    }
                }
                InputEvent::Key { key, down } => {
                    if down && key == Key::Delete && self.ctrl_alt() && b.secure_attention()? {
                        return Ok(());
                    }
                    // Every press goes on (a held key repeats); a key goes up once nobody holds it.
                    let held = self.held.entry(owner).or_default();
                    if down {
                        held.keys.insert(key);
                    } else if !held.keys.remove(&key) || self.key_held(key) {
                        // Releasing a key this session never pressed is harmless but pointless.
                        return Ok(());
                    }
                    b.key(key, down)?;
                }
                InputEvent::Text { text } => b.text(&text)?,
                InputEvent::ReleaseAll => self.release(b, owner),
            },
        }
        Ok(())
    }

    /// Move the pointer by (`dx`, `dy`), kept on the screens.
    fn move_by(&mut self, b: &mut dyn Backend, owner: Owner, dx: i32, dy: i32) -> Result<()> {
        if (dx, dy) == (0, 0) || b.mouse_rel(dx, dy)? {
            return Ok(());
        }
        let recent = self.moved_to.filter(|(_, at)| at.elapsed() < MOVES_TOGETHER).map(|(p, _)| p);
        let screens = self.all_screens();
        // Where it is (or, if this system cannot say, the middle of the shown screen).
        let Some(from) = recent.or_else(|| b.pointer()).or_else(|| screens.first().map(|r| middle(*r))) else {
            return Ok(());
        };
        let want = (from.0.saturating_add(dx), from.1.saturating_add(dy));
        let to = keep_on_screens(&screens, from, want);
        b.mouse_abs(to.0, to.1)?;
        self.moved_to = Some((to, Instant::now()));
        if let (Some(side), Some(edges)) = (pushed_side(want, to), &self.edges) {
            let _ = edges.send(EdgePush { owner, side, x: to.0, y: to.1 });
        }
        Ok(())
    }

    /// Every screen, or the shown one when they are not known.
    fn all_screens(&self) -> Vec<InputRect> {
        if self.screens.is_empty() { self.rect.into_iter().collect() } else { self.screens.clone() }
    }

    /// Press `key` once if the client wants it `want` and it is `now` here; not while the
    /// client holds it down itself (the keys menu, an older client).
    fn match_lock(&mut self, b: &mut dyn Backend, key: Key, want: Option<bool>, now: Option<bool>) -> Result<()> {
        if let (Some(want), Some(now)) = (want, now)
            && want != now
            && !self.key_held(key)
        {
            b.key(key, true)?;
            b.key(key, false)?;
        }
        Ok(())
    }

    fn ctrl_alt(&self) -> bool {
        let held = |a, b| self.key_held(a) || self.key_held(b);
        held(Key::ControlLeft, Key::ControlRight) && held(Key::AltLeft, Key::AltRight)
    }

    /// Some session holds `key` down.
    fn key_held(&self, key: Key) -> bool {
        self.held.values().any(|h| h.keys.contains(&key))
    }

    fn button_held(&self, button: MouseButton) -> bool {
        self.held.values().any(|h| h.buttons.contains(&button))
    }

    /// Let go of everything `owner` holds, except what another session still holds.
    fn release(&mut self, b: &mut dyn Backend, owner: Owner) {
        let held = self.held.remove(&owner).unwrap_or_default();
        // Release non-modifiers first so modifiers don't trigger shortcuts on the way up.
        let mut keys: Vec<Key> = held.keys.into_iter().filter(|&k| !self.key_held(k)).collect();
        keys.sort_by_key(|k| k.is_modifier());
        for k in keys {
            let _ = b.key(k, false);
        }
        for btn in held.buttons.into_iter().filter(|&x| !self.button_held(x)) {
            let _ = b.button(btn, false);
        }
        self.scroll_acc = (0.0, 0.0);
    }

    /// Let go of everything every session holds (the input thread is ending).
    fn release_all(&mut self, b: &mut dyn Backend) {
        let owners: Vec<Owner> = self.held.keys().copied().collect();
        for owner in owners {
            self.release(b, owner);
        }
    }
}

fn middle(r: InputRect) -> (i32, i32) {
    (r.x + (r.w / 2) as i32, r.y + (r.h / 2) as i32)
}

fn contains(r: &InputRect, (x, y): (i32, i32)) -> bool {
    x >= r.x && y >= r.y && x < r.x + r.w as i32 && y < r.y + r.h as i32
}

/// Where a pointer going from `from` to `to` ends up: `to` if that is on a screen; otherwise
/// as far as it gets on the screen it was on (or the nearest one), as a real mouse stops at
/// the edge. No screens known: wherever it goes.
pub fn keep_on_screens(screens: &[InputRect], from: (i32, i32), to: (i32, i32)) -> (i32, i32) {
    if screens.is_empty() || screens.iter().any(|r| contains(r, to)) {
        return to;
    }
    let clamp = |r: &InputRect, (x, y): (i32, i32)| {
        (x.clamp(r.x, r.x + r.w.max(1) as i32 - 1), y.clamp(r.y, r.y + r.h.max(1) as i32 - 1))
    };
    let distance = |r: &InputRect| {
        let (cx, cy) = clamp(r, from);
        (cx - from.0).unsigned_abs() as u64 + (cy - from.1).unsigned_abs() as u64
    };
    let on = screens.iter().find(|r| contains(r, from)).or_else(|| screens.iter().min_by_key(|r| distance(r)));
    on.map_or(to, |r| clamp(r, to))
}

/// Which edge a move that wanted to reach `want` but was kept at `got` pushed past: the axis
/// it overshot most (the horizontal one on a tie); `None` when it was not held back.
pub fn pushed_side(want: (i32, i32), got: (i32, i32)) -> Option<Side> {
    let (ox, oy) = (want.0 - got.0, want.1 - got.1);
    if (ox, oy) == (0, 0) {
        None
    } else if ox.unsigned_abs() >= oy.unsigned_abs() {
        Some(if ox < 0 { Side::Left } else { Side::Right })
    } else {
        Some(if oy < 0 { Side::Top } else { Side::Bottom })
    }
}

/// Normalized 0..=65535 → absolute coordinates inside `r`.
pub fn map_point(r: InputRect, x: u16, y: u16) -> (i32, i32) {
    let fx = x as f64 / 65535.0;
    let fy = y as f64 / 65535.0;
    let px = r.x + (fx * (r.w.saturating_sub(1)) as f64).round() as i32;
    let py = r.y + (fy * (r.h.saturating_sub(1)) as f64).round() as i32;
    (px, py)
}

/// Absolute coordinates → normalized inside `r` (the inverse of [`map_point`]).
pub fn unmap_point(r: InputRect, x: i32, y: i32) -> Pointer {
    let inside = x >= r.x && y >= r.y && x < r.x + r.w as i32 && y < r.y + r.h as i32;
    if !inside {
        return Pointer::UNKNOWN;
    }
    let n = |v: i32, len: u32| {
        ((v as f64 / len.saturating_sub(1).max(1) as f64) * 65535.0).round().clamp(0.0, 65535.0) as u16
    };
    Pointer { x: n(x - r.x, r.w), y: n(y - r.y, r.h), visible: true }
}

struct LogBackend;

impl Backend for LogBackend {
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        tracing::debug!("fake input: key {key:?} down={down}");
        Ok(())
    }
    fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
        tracing::trace!("fake input: mouse {x},{y}");
        Ok(())
    }
    fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
        tracing::debug!("fake input: button {b:?} down={down}");
        Ok(())
    }
    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        tracing::debug!("fake input: scroll {dx},{dy}");
        Ok(())
    }
    fn text(&mut self, s: &str) -> Result<()> {
        tracing::debug!("fake input: text {} chars", s.chars().count());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn platform_backend() -> Result<Box<dyn Backend>> {
    Ok(Box::new(win::WinBackend))
}

#[cfg(windows)]
mod win {
    use super::*;
    use crate::keymap::{self, WinKey};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    };

    pub struct WinBackend;

    fn send(inputs: &[INPUT]) -> Result<()> {
        let n = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
        if n as usize != inputs.len() {
            // Typically UIPI: the foreground window is elevated and we are not.
            anyhow::bail!("SendInput injected {n}/{} events (is an elevated window focused?)", inputs.len());
        }
        Ok(())
    }

    fn kbd(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        }
    }

    fn mouse(dx: i32, dy: i32, data: i32, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    impl Backend for WinBackend {
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            let up = if down { 0 } else { KEYEVENTF_KEYUP };
            match keymap::windows(key) {
                Some(WinKey::Scan { code, ext }) => {
                    let flags = KEYEVENTF_SCANCODE | up | if ext { KEYEVENTF_EXTENDEDKEY } else { 0 };
                    send(&[kbd(0, code, flags)])
                }
                Some(WinKey::Vk(vk)) => send(&[kbd(vk, 0, up)]),
                None => Ok(()),
            }
        }

        fn secure_attention(&mut self) -> Result<bool> {
            // Only the service's host (SYSTEM) may ask Windows for it.
            if !crate::win::proc::is_system() {
                return Ok(false);
            }
            crate::win::sas::send()?;
            Ok(true)
        }

        fn caps_lock(&mut self) -> Option<bool> {
            // The toggle bit; this thread has no window, so it is the keyboard's own state.
            Some(unsafe { GetKeyState(VK_CAPITAL as i32) } & 1 != 0)
        }

        fn num_lock(&mut self) -> Option<bool> {
            Some(unsafe { GetKeyState(VK_NUMLOCK as i32) } & 1 != 0)
        }

        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            let (vx, vy, vw, vh) = unsafe {
                (
                    GetSystemMetrics(SM_XVIRTUALSCREEN),
                    GetSystemMetrics(SM_YVIRTUALSCREEN),
                    GetSystemMetrics(SM_CXVIRTUALSCREEN),
                    GetSystemMetrics(SM_CYVIRTUALSCREEN),
                )
            };
            let nx = (((x - vx) as i64 * 65535) / (vw.max(2) - 1) as i64) as i32;
            let ny = (((y - vy) as i64 * 65535) / (vh.max(2) - 1) as i64) as i32;
            send(&[mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)])
        }

        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            let (flags, data) = match (b, down) {
                (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, 1),
                (MouseButton::Back, false) => (MOUSEEVENTF_XUP, 1),
                (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
                (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, 2),
            };
            send(&[mouse(0, 0, data, flags)])
        }

        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            const WHEEL_DELTA: i32 = 120;
            let mut v = Vec::new();
            if dy != 0 {
                v.push(mouse(0, 0, dy * WHEEL_DELTA, MOUSEEVENTF_WHEEL));
            }
            if dx != 0 {
                v.push(mouse(0, 0, dx * WHEEL_DELTA, MOUSEEVENTF_HWHEEL));
            }
            send(&v)
        }

        fn text(&mut self, s: &str) -> Result<()> {
            let mut v = Vec::new();
            for unit in s.encode_utf16() {
                v.push(kbd(0, unit, KEYEVENTF_UNICODE));
                v.push(kbd(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
            }
            send(&v)
        }

        fn pointer(&mut self) -> Option<(i32, i32)> {
            let mut p = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
            (unsafe { GetCursorPos(&mut p) } != 0).then_some((p.x, p.y))
        }

        fn block_local(&mut self, on: bool) -> Result<()> {
            // Only this thread may unblock what it blocked; injected input goes on working.
            if unsafe { BlockInput(on as i32) } == 0 {
                anyhow::bail!(
                    "Windows refused ({}): it needs rdesk installed as a service",
                    std::io::Error::last_os_error()
                );
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// macOS / Linux (enigo)
// ---------------------------------------------------------------------------

/// Phones: no input backend yet (Android's accessibility service comes next).
#[cfg(any(target_os = "android", target_os = "ios"))]
fn platform_backend() -> Result<Box<dyn Backend>> {
    Err(anyhow::anyhow!("remote control of a phone is not available yet"))
}

/// A server without a screen: no keyboard or mouse to drive (its sessions have no picture).
#[cfg(headless)]
fn platform_backend() -> Result<Box<dyn Backend>> {
    Ok(Box::new(LogBackend))
}

#[cfg(all(desktop, not(windows)))]
fn platform_backend() -> Result<Box<dyn Backend>> {
    // No display: nothing to type into (its sessions have no picture).
    if crate::capture::screenless() {
        return Ok(Box::new(LogBackend));
    }
    #[cfg(target_os = "linux")]
    if crate::wayland::active() {
        return Ok(Box::new(crate::wayland::Input::new()?));
    }
    // The display first: enigo takes the main one as it makes itself.
    #[cfg(target_os = "macos")]
    let enigo = Remade::new(main_display(), new_enigo()?);
    #[cfg(not(target_os = "macos"))]
    let enigo = new_enigo()?;
    Ok(Box::new(EnigoBackend {
        enigo,
        #[cfg(target_os = "linux")]
        x11: x11_locks::Locks::open(),
    }))
}

/// A value made for a `key` (the macOS enigo, for the main display it found when made), made
/// again once the key changes.
#[cfg(any(test, all(desktop, target_os = "macos")))]
struct Remade<K, T> {
    key: K,
    value: T,
}

#[cfg(any(test, all(desktop, target_os = "macos")))]
impl<K: PartialEq + std::fmt::Debug, T> Remade<K, T> {
    fn new(key: K, value: T) -> Self {
        Self { key, value }
    }

    /// The value for `key`, made again with `make` if the key changed. One that cannot be
    /// made now leaves the old one, and the next call tries again.
    fn get(&mut self, key: K, make: impl FnOnce() -> Result<T>) -> &mut T {
        if key != self.key {
            match make() {
                Ok(value) => {
                    tracing::info!("input injection made again: the main display is {key:?} now, was {:?}", self.key);
                    self.value = value;
                    self.key = key;
                }
                Err(e) => tracing::debug!("input injection not made again for display {key:?}: {e:#}"),
            }
        }
        &mut self.value
    }
}

/// The display macOS calls the main one now (the one with the menu bar, at 0,0).
#[cfg(all(desktop, target_os = "macos"))]
fn main_display() -> u32 {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
    }
    // SAFETY: a plain query.
    unsafe { CGMainDisplayID() }
}

/// enigo as the host uses it: what it types carries rdesk's mark.
#[cfg(all(desktop, not(windows)))]
fn enigo_settings() -> enigo::Settings {
    enigo::Settings { event_source_user_data: Some(rdesk_common::INJECTED_MARK), ..Default::default() }
}

#[cfg(all(desktop, not(windows)))]
fn new_enigo() -> Result<enigo::Enigo> {
    enigo::Enigo::new(&enigo_settings())
        .map_err(|e| anyhow::anyhow!("{e:?} (macOS: grant Accessibility; Linux: needs an X11 session)"))
}

#[cfg(all(desktop, not(windows)))]
struct EnigoBackend {
    /// On macOS, made again when the main display changes: enigo turns the system's pointer
    /// position around by the height of the main display it found when made, so after a
    /// monitor is plugged in, unplugged or made the main one it would read the pointer (and
    /// click) above where it is, and moves after a pause would jump it to the top.
    #[cfg(target_os = "macos")]
    enigo: Remade<u32, enigo::Enigo>,
    #[cfg(not(target_os = "macos"))]
    enigo: enigo::Enigo,
    /// The X server, to ask it for Caps Lock.
    #[cfg(target_os = "linux")]
    x11: Option<x11_locks::Locks>,
}

/// Caps Lock and Num Lock on X11: the modifiers the server reports with the pointer (Lock,
/// and Mod2, where every common keymap puts Num Lock).
#[cfg(all(desktop, target_os = "linux"))]
mod x11_locks {
    use x11rb::connection::Connection as _;
    use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask, Window};
    use x11rb::rust_connection::RustConnection;

    pub struct Locks {
        conn: RustConnection,
        root: Window,
    }

    impl Locks {
        pub fn open() -> Option<Self> {
            let (conn, screen) =
                x11rb::connect(None).inspect_err(|e| tracing::debug!("no X server for Caps Lock: {e}")).ok()?;
            let root = conn.setup().roots.get(screen)?.root;
            Some(Self { conn, root })
        }

        fn mask(&self) -> Option<KeyButMask> {
            Some(self.conn.query_pointer(self.root).ok()?.reply().ok()?.mask)
        }

        pub fn caps(&self) -> Option<bool> {
            Some(self.mask()?.contains(KeyButMask::LOCK))
        }

        pub fn num(&self) -> Option<bool> {
            Some(self.mask()?.contains(KeyButMask::MOD2))
        }
    }
}

#[cfg(all(desktop, target_os = "macos"))]
impl EnigoBackend {
    fn enigo(&mut self) -> &mut enigo::Enigo {
        self.enigo.get(main_display(), new_enigo)
    }
}

#[cfg(all(desktop, not(windows), not(target_os = "macos")))]
impl EnigoBackend {
    fn enigo(&mut self) -> &mut enigo::Enigo {
        &mut self.enigo
    }
}

#[cfg(all(desktop, not(windows)))]
impl Backend for EnigoBackend {
    fn key(&mut self, key: Key, down: bool) -> Result<()> {
        use enigo::{Direction, Keyboard};
        #[cfg(target_os = "macos")]
        let code = crate::keymap::macos(key);
        #[cfg(not(target_os = "macos"))]
        let code = crate::keymap::evdev(key).map(|c| c + 8);
        let Some(code) = code else { return Ok(()) };
        let dir = if down { Direction::Press } else { Direction::Release };
        self.enigo().raw(code, dir).map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
        use enigo::{Coordinate, Mouse};
        self.enigo().move_mouse(x, y, Coordinate::Abs).map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
        use enigo::{Button, Direction, Mouse};
        let btn = match b {
            MouseButton::Left => Button::Left,
            MouseButton::Right => Button::Right,
            MouseButton::Middle => Button::Middle,
            MouseButton::Back => Button::Back,
            MouseButton::Forward => Button::Forward,
        };
        let dir = if down { Direction::Press } else { Direction::Release };
        self.enigo().button(btn, dir).map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
        use enigo::{Axis, Mouse};
        // enigo: positive = down / right.
        if dy != 0 {
            self.enigo().scroll(-dy, Axis::Vertical).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        if dx != 0 {
            self.enigo().scroll(dx, Axis::Horizontal).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
        Ok(())
    }

    fn text(&mut self, s: &str) -> Result<()> {
        use enigo::Keyboard;
        self.enigo().text(s).map_err(|e| anyhow::anyhow!("{e:?}"))
    }

    fn pointer(&mut self) -> Option<(i32, i32)> {
        use enigo::Mouse;
        self.enigo().location().ok()
    }

    #[cfg(target_os = "linux")]
    fn caps_lock(&mut self) -> Option<bool> {
        self.x11.as_ref()?.caps()
    }

    #[cfg(target_os = "linux")]
    fn num_lock(&mut self) -> Option<bool> {
        self.x11.as_ref()?.num()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(all(desktop, not(windows)))]
    #[test]
    fn what_the_host_types_is_marked_as_rdesks() {
        assert_eq!(super::enigo_settings().event_source_user_data, Some(rdesk_common::INJECTED_MARK));
    }
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_value_is_made_again_when_what_it_was_made_for_changes() {
        let mut made = 0;
        let mut v = Remade::new(1, "first");
        assert_eq!(*v.get(1, || unreachable!("same key: kept")), "first");
        assert_eq!(
            *v.get(2, || {
                made += 1;
                Ok("second")
            }),
            "second"
        );
        assert_eq!(*v.get(2, || unreachable!("made already for this key")), "second");
        assert_eq!(made, 1);
    }

    #[test]
    fn a_value_that_cannot_be_made_again_is_kept_and_tried_next_time() {
        let mut v = Remade::new(1, "first");
        assert_eq!(*v.get(2, || anyhow::bail!("not now")), "first");
        assert_eq!(*v.get(2, || Ok("second")), "second");
    }

    #[test]
    fn pointer_maps_back_to_input_coordinates() {
        let r = InputRect { x: 1920, y: -200, w: 2560, h: 1440 };
        for (x, y) in [(0u16, 0u16), (65535, 65535), (32768, 1000), (12345, 54321)] {
            let (px, py) = map_point(r, x, y);
            let p = unmap_point(r, px, py);
            assert!(p.visible);
            assert!(p.x.abs_diff(x) <= 26 && p.y.abs_diff(y) <= 46, "{x},{y} → {px},{py} → {p:?}");
        }
        assert!(!unmap_point(r, 100, 100).visible, "on another monitor");
        assert!(!unmap_point(r, 1920 + 2560, 0).visible, "just past the right edge");
    }

    #[derive(Default, Clone)]
    struct Rec(Arc<Mutex<Vec<String>>>);

    impl Backend for Rec {
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            self.0.lock().unwrap().push(format!("key {key:?} {down}"));
            Ok(())
        }
        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            self.0.lock().unwrap().push(format!("move {x} {y}"));
            Ok(())
        }
        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            self.0.lock().unwrap().push(format!("btn {b:?} {down}"));
            Ok(())
        }
        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            self.0.lock().unwrap().push(format!("scroll {dx} {dy}"));
            Ok(())
        }
        fn text(&mut self, s: &str) -> Result<()> {
            self.0.lock().unwrap().push(format!("text {s}"));
            Ok(())
        }
    }

    /// Sends Ctrl+Alt+Del itself, as the service's host does.
    struct Sas(Rec);

    impl Backend for Sas {
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            self.0.key(key, down)
        }
        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            self.0.mouse_abs(x, y)
        }
        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            self.0.button(b, down)
        }
        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            self.0.scroll(dx, dy)
        }
        fn text(&mut self, s: &str) -> Result<()> {
            self.0.text(s)
        }
        fn secure_attention(&mut self) -> Result<bool> {
            self.0.0.lock().unwrap().push("SAS".into());
            Ok(true)
        }
    }

    #[test]
    fn ctrl_alt_del_becomes_the_real_one_where_the_backend_can() {
        let keys = |s: &mut State, b: &mut dyn Backend| {
            for (key, down) in [
                (Key::ControlRight, true),
                (Key::AltLeft, true),
                (Key::Delete, true),
                (Key::Delete, false),
                (Key::AltLeft, false),
                (Key::ControlRight, false),
            ] {
                s.handle(b, InputCmd::Event(NORMAL, InputEvent::Key { key, down })).unwrap();
            }
        };
        let rec = Rec::default();
        keys(&mut State::default(), &mut Sas(rec.clone()));
        let log = rec.0.lock().unwrap().clone();
        assert_eq!(
            log,
            ["key ControlRight true", "key AltLeft true", "SAS", "key AltLeft false", "key ControlRight false"]
        );
        // A backend that cannot just injects the keys.
        let rec = Rec::default();
        keys(&mut State::default(), &mut rec.clone());
        assert_eq!(rec.0.lock().unwrap().len(), 6);
    }

    struct Failing(Arc<Mutex<u32>>);

    impl Backend for Failing {
        fn key(&mut self, _: Key, _: bool) -> Result<()> {
            *self.0.lock().unwrap() += 1;
            anyhow::bail!("SendInput injected 0/1 events")
        }
        fn mouse_abs(&mut self, _: i32, _: i32) -> Result<()> {
            Ok(())
        }
        fn button(&mut self, _: MouseButton, _: bool) -> Result<()> {
            *self.0.lock().unwrap() += 1;
            anyhow::bail!("SendInput injected 0/1 events")
        }
        fn scroll(&mut self, _: i32, _: i32) -> Result<()> {
            Ok(())
        }
        fn text(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn failures_are_reported_once_per_interval_and_input_keeps_flowing() {
        let calls = Arc::new(Mutex::new(0));
        let c2 = calls.clone();
        let inj = Injector::spawn_with(move || Box::new(Failing(c2)), false);
        let mut rx = inj.subscribe();
        for _ in 0..3 {
            inj.event(InputEvent::MouseButton { button: MouseButton::Left, down: true });
            inj.event(InputEvent::MouseButton { button: MouseButton::Left, down: false });
        }
        inj.event(InputEvent::Key { key: Key::KeyA, down: true });
        let deadline = Instant::now() + Duration::from_secs(5);
        while *calls.lock().unwrap() < 7 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        // The thread survived every failure and handled all seven events…
        assert_eq!(*calls.lock().unwrap(), 7);
        // …but told the user only once.
        let first = rx.try_recv().unwrap();
        assert!(first.contains("Remote input failed on the host"), "{first}");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn presses_are_what_we_check() {
        assert!(is_press(&InputCmd::Event(NORMAL, InputEvent::MouseButton { button: MouseButton::Left, down: true })));
        assert!(!is_press(&InputCmd::Event(
            NORMAL,
            InputEvent::MouseButton { button: MouseButton::Left, down: false }
        )));
        assert!(is_press(&InputCmd::Event(NORMAL, InputEvent::Key { key: Key::KeyA, down: true })));
        assert!(!is_press(&InputCmd::Event(NORMAL, InputEvent::MouseMove { x: 1, y: 1 })));
    }

    #[test]
    fn moves_by_an_offset_stay_on_the_screens() {
        // Two screens side by side, the right one shorter and lower.
        let left = InputRect { x: 0, y: 0, w: 1920, h: 1080 };
        let right = InputRect { x: 1920, y: 200, w: 1280, h: 720 };
        let screens = [left, right];
        // Across to the other screen, and back.
        assert_eq!(keep_on_screens(&screens, (1900, 500), (1950, 510)), (1950, 510));
        assert_eq!(keep_on_screens(&screens, (1950, 510), (1900, 500)), (1900, 500));
        // Off the left edge, the top, the corner: it stops at the edge.
        assert_eq!(keep_on_screens(&screens, (10, 500), (-40, 520)), (0, 520));
        assert_eq!(keep_on_screens(&screens, (500, 5), (530, -100)), (530, 0));
        assert_eq!(keep_on_screens(&screens, (3100, 850), (3300, 1000)), (3199, 919));
        // Along the right screen's top edge toward where the left one is taller: it stays.
        assert_eq!(keep_on_screens(&screens, (2000, 200), (1990, 150)), (1990, 200));
        // From nowhere known: onto the nearest screen.
        assert_eq!(keep_on_screens(&screens, (5000, 300), (5010, 300)), (3199, 300));
        assert_eq!(keep_on_screens(&[], (5, 5), (-5, -5)), (-5, -5));
    }

    /// A pointer the system moves where it is told, and tells where it is.
    #[derive(Default)]
    struct Pointing {
        rec: Rec,
        at: Option<(i32, i32)>,
        asked: u32,
    }

    impl Backend for Pointing {
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            self.rec.key(key, down)
        }
        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            if self.at.is_some() {
                self.at = Some((x, y));
            }
            self.rec.mouse_abs(x, y)
        }
        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            self.rec.button(b, down)
        }
        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            self.rec.scroll(dx, dy)
        }
        fn text(&mut self, s: &str) -> Result<()> {
            self.rec.text(s)
        }
        fn pointer(&mut self) -> Option<(i32, i32)> {
            self.asked += 1;
            self.at
        }
    }

    #[test]
    fn moves_by_an_offset_start_where_the_pointer_is() {
        let screen = InputRect { x: 0, y: 0, w: 1000, h: 800 };
        let mut b = Pointing { at: Some((100, 100)), ..Default::default() };
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Screens(vec![screen])).unwrap();
        let by = |dx, dy| InputCmd::Event(NORMAL, InputEvent::MouseMoveBy { dx, dy });
        s.handle(&mut b, by(10, -5)).unwrap();
        s.handle(&mut b, by(10, -5)).unwrap();
        s.handle(&mut b, by(0, 0)).unwrap();
        s.handle(&mut b, by(-500, -500)).unwrap();
        assert_eq!(b.rec.0.lock().unwrap().clone(), ["move 110 95", "move 120 90", "move 0 0"]);
        // Asked once: the next ones went on from where the last one put it.
        assert_eq!(b.asked, 1);

        // Someone moved it at the computer, and the moves paused: from where it is now.
        b.at = Some((600, 600));
        s.moved_to = s.moved_to.map(|(p, at)| (p, at - MOVES_TOGETHER));
        s.handle(&mut b, by(1, 1)).unwrap();
        assert_eq!(b.rec.0.lock().unwrap().last().unwrap(), "move 601 601");

        // A system that cannot say where it is: from the middle of the screen.
        let mut b = Pointing::default();
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Monitor(screen)).unwrap();
        s.handle(&mut b, by(3, 4)).unwrap();
        assert_eq!(b.rec.0.lock().unwrap().clone(), ["move 503 404"]);
    }

    /// A state that reports edge pushes, and where they go.
    fn with_edges(screens: Vec<InputRect>) -> (State, broadcast::Receiver<EdgePush>) {
        let (tx, rx) = broadcast::channel(16);
        let mut s = State { edges: Some(tx), ..Default::default() };
        let mut b = Rec::default();
        s.handle(&mut b, InputCmd::Screens(screens)).unwrap();
        (s, rx)
    }

    const FULL_HD: InputRect = InputRect { x: 0, y: 0, w: 1920, h: 1080 };

    #[test]
    fn pushing_past_the_right_edge_reports_it() {
        let (mut s, mut rx) = with_edges(vec![FULL_HD]);
        let mut b = Pointing { at: Some((1910, 500)), ..Default::default() };
        s.handle(&mut b, InputCmd::Event(5, InputEvent::MouseMoveBy { dx: 30, dy: 0 })).unwrap();
        assert_eq!(b.rec.0.lock().unwrap().clone(), ["move 1919 500"]);
        assert_eq!(rx.try_recv().unwrap(), EdgePush { owner: 5, side: Side::Right, x: 1919, y: 500 });
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn moving_inside_the_screens_reports_nothing() {
        let (mut s, mut rx) = with_edges(vec![FULL_HD]);
        let mut b = Pointing { at: Some((960, 540)), ..Default::default() };
        s.handle(&mut b, InputCmd::Event(5, InputEvent::MouseMoveBy { dx: 5, dy: 0 })).unwrap();
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn crossing_between_two_screens_of_this_computer_is_not_an_edge() {
        let right = InputRect { x: 1920, y: 0, w: 1920, h: 1080 };
        let (mut s, mut rx) = with_edges(vec![FULL_HD, right]);
        let mut b = Pointing { at: Some((1915, 500)), ..Default::default() };
        s.handle(&mut b, InputCmd::Event(5, InputEvent::MouseMoveBy { dx: 10, dy: 0 })).unwrap();
        assert_eq!(b.rec.0.lock().unwrap().clone(), ["move 1925 500"]);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn corner_push_reports_the_larger_overshoot() {
        assert_eq!(pushed_side((1925, -40), (1919, 0)), Some(Side::Top));
        assert_eq!(pushed_side((1960, -5), (1919, 0)), Some(Side::Right));
        assert_eq!(pushed_side((-3, 900), (0, 900)), Some(Side::Left));
        assert_eq!(pushed_side((10, 1100), (10, 1079)), Some(Side::Bottom));
        assert_eq!(pushed_side((10, 10), (10, 10)), None);
        assert_eq!(pushed_side((-5, -5), (0, 0)), Some(Side::Left), "a tie goes to the horizontal axis");
    }

    #[test]
    fn systems_that_move_by_themselves_report_no_edges() {
        let (mut s, mut rx) = with_edges(vec![FULL_HD]);
        let rec = Rec::default();
        let mut b = Relative(rec.clone());
        s.handle(&mut b, InputCmd::Event(5, InputEvent::MouseMoveBy { dx: 5000, dy: 0 })).unwrap();
        assert!(rx.try_recv().is_err());
        let (tx, mut exact) = tokio::sync::oneshot::channel();
        s.handle(&mut b, InputCmd::Exact(tx)).unwrap();
        assert_eq!(exact.try_recv(), Ok(false));
        let (tx, mut exact) = tokio::sync::oneshot::channel();
        s.handle(&mut Rec::default(), InputCmd::Exact(tx)).unwrap();
        assert_eq!(exact.try_recv(), Ok(true));
    }

    #[test]
    fn entering_at_a_point_puts_the_pointer_there_kept_on_the_screens() {
        let (mut s, _rx) = with_edges(vec![FULL_HD]);
        let rec = Rec::default();
        let mut b = rec.clone();
        s.handle(&mut b, InputCmd::EnterAt(5, 0, 300)).unwrap();
        s.handle(&mut b, InputCmd::EnterAt(5, -50, 300)).unwrap();
        assert_eq!(rec.0.lock().unwrap().clone(), ["move 0 300", "move 0 300"]);
        assert_eq!(s.moved_to.map(|(p, _)| p), Some((0, 300)));
    }

    /// A system that moves the pointer by an offset itself (Wayland's portal).
    struct Relative(Rec);

    impl Backend for Relative {
        fn moves_itself(&mut self) -> bool {
            true
        }
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            self.0.key(key, down)
        }
        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            self.0.mouse_abs(x, y)
        }
        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            self.0.button(b, down)
        }
        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            self.0.scroll(dx, dy)
        }
        fn text(&mut self, s: &str) -> Result<()> {
            self.0.text(s)
        }
        fn mouse_rel(&mut self, dx: i32, dy: i32) -> Result<bool> {
            self.0.0.lock().unwrap().push(format!("by {dx} {dy}"));
            Ok(true)
        }
    }

    #[test]
    fn systems_that_move_by_an_offset_do_it_themselves() {
        let rec = Rec::default();
        let mut s = State::default();
        s.handle(&mut Relative(rec.clone()), InputCmd::Event(NORMAL, InputEvent::MouseMoveBy { dx: -7, dy: 3 }))
            .unwrap();
        assert_eq!(rec.0.lock().unwrap().clone(), ["by -7 3"]);
    }

    #[test]
    fn maps_corners_onto_monitor_rect() {
        let r = InputRect { x: -1920, y: 0, w: 1920, h: 1080 };
        assert_eq!(map_point(r, 0, 0), (-1920, 0));
        assert_eq!(map_point(r, 65535, 65535), (-1, 1079));
        assert_eq!(map_point(r, 32768, 32768), (-960, 540));
    }

    #[test]
    fn release_all_lifts_everything_modifiers_last() {
        let rec = Rec::default();
        let mut b = rec.clone();
        let mut s = State::default();
        for ev in [
            InputEvent::Key { key: Key::ControlLeft, down: true },
            InputEvent::Key { key: Key::KeyC, down: true },
            InputEvent::MouseButton { button: MouseButton::Left, down: true },
            InputEvent::ReleaseAll,
        ] {
            s.handle(&mut b, InputCmd::Event(NORMAL, ev)).unwrap();
        }
        let log = rec.0.lock().unwrap().clone();
        assert_eq!(log[3..], ["key KeyC false", "key ControlLeft false", "btn Left false"].map(String::from));
        assert!(s.held.is_empty());
    }

    fn log(rec: &Rec) -> Vec<String> {
        rec.0.lock().unwrap().clone()
    }

    #[test]
    fn release_all_of_one_owner_keeps_the_others_keys() {
        let rec = Rec::default();
        let mut b = rec.clone();
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::Key { key: Key::ShiftLeft, down: true })).unwrap();
        s.handle(&mut b, InputCmd::Event(5, InputEvent::Key { key: Key::KeyA, down: true })).unwrap();
        s.handle(&mut b, InputCmd::Event(5, InputEvent::ReleaseAll)).unwrap();
        assert_eq!(log(&rec), ["key ShiftLeft true", "key KeyA true", "key KeyA false"].map(String::from));
    }

    #[test]
    fn a_key_two_owners_hold_goes_up_when_both_let_go() {
        let rec = Rec::default();
        let mut b = rec.clone();
        let mut s = State::default();
        let key = |down| InputEvent::Key { key: Key::ControlLeft, down };
        s.handle(&mut b, InputCmd::Event(1, key(true))).unwrap();
        s.handle(&mut b, InputCmd::Event(2, key(true))).unwrap();
        s.handle(&mut b, InputCmd::Event(1, key(false))).unwrap();
        assert_eq!(log(&rec), ["key ControlLeft true", "key ControlLeft true"].map(String::from));
        s.handle(&mut b, InputCmd::Event(2, key(false))).unwrap();
        assert_eq!(log(&rec).last().unwrap(), "key ControlLeft false");
        assert_eq!(log(&rec).len(), 3);
    }

    #[test]
    fn buttons_are_kept_per_owner_too() {
        let rec = Rec::default();
        let mut b = rec.clone();
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::MouseButton { button: MouseButton::Left, down: true }))
            .unwrap();
        s.handle(&mut b, InputCmd::Event(5, InputEvent::MouseButton { button: MouseButton::Right, down: true }))
            .unwrap();
        s.handle(&mut b, InputCmd::Event(5, InputEvent::ReleaseAll)).unwrap();
        assert_eq!(log(&rec), ["btn Left true", "btn Right true", "btn Right false"].map(String::from));
        s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::ReleaseAll)).unwrap();
        assert_eq!(log(&rec).last().unwrap(), "btn Left false");
    }

    #[test]
    fn stray_key_up_is_ignored_and_scroll_accumulates() {
        let rec = Rec::default();
        let mut b = rec.clone();
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::Key { key: Key::KeyA, down: false })).unwrap();
        for _ in 0..3 {
            s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::Scroll { dx: 0.0, dy: 0.4 })).unwrap();
        }
        assert_eq!(rec.0.lock().unwrap().clone(), vec!["scroll 0 1".to_string()]);
    }

    /// A keyboard whose Caps Lock and Num Lock a press toggles, like a computer's.
    struct Lockable {
        rec: Rec,
        caps: Option<bool>,
        num: Option<bool>,
    }

    impl Backend for Lockable {
        fn key(&mut self, key: Key, down: bool) -> Result<()> {
            match key {
                Key::CapsLock if down => self.caps = self.caps.map(|c| !c),
                Key::NumLock if down => self.num = self.num.map(|c| !c),
                _ => {}
            }
            self.rec.key(key, down)
        }
        fn mouse_abs(&mut self, x: i32, y: i32) -> Result<()> {
            self.rec.mouse_abs(x, y)
        }
        fn button(&mut self, b: MouseButton, down: bool) -> Result<()> {
            self.rec.button(b, down)
        }
        fn scroll(&mut self, dx: i32, dy: i32) -> Result<()> {
            self.rec.scroll(dx, dy)
        }
        fn text(&mut self, s: &str) -> Result<()> {
            self.rec.text(s)
        }
        fn caps_lock(&mut self) -> Option<bool> {
            self.caps
        }
        fn num_lock(&mut self) -> Option<bool> {
            self.num
        }
    }

    #[test]
    fn caps_lock_follows_the_client() {
        let rec = Rec::default();
        let mut b = Lockable { rec: rec.clone(), caps: Some(true), num: None };
        let mut s = State::default();
        // Stuck on here, off at the client: one press turns it off; the same again does nothing.
        s.handle(&mut b, InputCmd::Locks { caps: false, num: None }).unwrap();
        s.handle(&mut b, InputCmd::Locks { caps: false, num: None }).unwrap();
        assert_eq!(b.caps, Some(false));
        assert_eq!(rec.0.lock().unwrap().clone(), ["key CapsLock true", "key CapsLock false"]);
        s.handle(&mut b, InputCmd::Locks { caps: true, num: Some(true) }).unwrap();
        assert_eq!(b.caps, Some(true));

        // Held by the client (the keys menu): left alone.
        s.handle(&mut b, InputCmd::Event(NORMAL, InputEvent::Key { key: Key::CapsLock, down: true })).unwrap();
        s.handle(&mut b, InputCmd::Locks { caps: true, num: Some(true) }).unwrap();
        assert_eq!(rec.0.lock().unwrap().len(), 5);

        // A backend that cannot tell: nothing pressed.
        let rec = Rec::default();
        let mut b = Lockable { rec: rec.clone(), caps: None, num: None };
        State::default().handle(&mut b, InputCmd::Locks { caps: true, num: Some(true) }).unwrap();
        assert!(rec.0.lock().unwrap().is_empty());
    }

    /// The desktop is not there yet: input fails with the reason, then works once it is.
    #[test]
    fn input_waits_for_the_desktop() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static TRIES: AtomicU32 = AtomicU32::new(0);
        fn make() -> Result<Box<dyn Backend>> {
            if TRIES.fetch_add(1, Ordering::SeqCst) < 2 {
                anyhow::bail!("no X server yet")
            }
            Ok(Box::new(Rec::default()))
        }
        let Err(first) = make() else { panic!("the first try must fail") };
        let mut b = Retrying::new(make, first, Duration::ZERO);
        let e = b.mouse_abs(1, 2).unwrap_err();
        assert!(format!("{e:#}").contains("no X server yet"), "{e:#}");
        assert_eq!(b.pointer(), None);
        // The third try finds it: input flows from then on, with no more tries.
        b.button(MouseButton::Left, true).unwrap();
        b.button(MouseButton::Left, false).unwrap();
        assert_eq!(TRIES.load(Ordering::SeqCst), 3);

        // Not more often than asked.
        let mut slow = Retrying::new(make, anyhow::anyhow!("not yet"), Duration::from_secs(3600));
        let before = TRIES.load(Ordering::SeqCst);
        assert!(slow.key(Key::KeyA, true).is_err());
        assert_eq!(TRIES.load(Ordering::SeqCst), before);
    }

    /// A system that moves the pointer itself says so before its input has started (Wayland's
    /// portal, not ready yet), without starting it just to be asked.
    #[test]
    fn a_system_still_starting_says_whether_it_moves_by_itself() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static TRIES: AtomicU32 = AtomicU32::new(0);
        fn make() -> Result<Box<dyn Backend>> {
            TRIES.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("the portal is not ready")
        }
        let mut wayland = Retrying::new(make, anyhow::anyhow!("not yet"), Duration::ZERO).moving_itself(true);
        assert!(wayland.moves_itself());
        let mut other = Retrying::new(make, anyhow::anyhow!("not yet"), Duration::ZERO);
        assert!(!other.moves_itself());
        assert_eq!(TRIES.load(Ordering::SeqCst), 0);
        // Once started, the backend answers.
        let mut started =
            Retrying::new(|| Ok(Box::new(Relative(Rec::default()))), anyhow::anyhow!("x"), Duration::ZERO);
        started.key(Key::KeyA, true).unwrap();
        assert!(started.moves_itself());
    }

    #[test]
    fn num_lock_follows_the_client_that_has_one() {
        let rec = Rec::default();
        let mut b = Lockable { rec: rec.clone(), caps: Some(false), num: Some(false) };
        let mut s = State::default();
        s.handle(&mut b, InputCmd::Locks { caps: false, num: Some(true) }).unwrap();
        assert_eq!(b.num, Some(true));
        assert_eq!(rec.0.lock().unwrap().clone(), ["key NumLock true", "key NumLock false"]);
        // A Mac has none: Num Lock here stays as it is.
        s.handle(&mut b, InputCmd::Locks { caps: false, num: None }).unwrap();
        assert_eq!(b.num, Some(true));
        assert_eq!(rec.0.lock().unwrap().len(), 2);
    }
}
