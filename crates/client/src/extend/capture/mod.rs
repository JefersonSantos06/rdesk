//! This computer's keyboard and mouse, taken while a group runs. The real captures come per
//! system later; until then only a fake, for tests and development.

pub mod decode;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as platform;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
mod x11;

use std::sync::Mutex;

use anyhow::Result;

use super::coordinator::{Local, Verdict};
use super::geometry::ScreenRect;

/// Called on the capture's own thread for each input; must answer at once.
pub type Sink = Box<dyn FnMut(Local) -> Verdict + Send>;

/// This computer's physical keyboard and mouse.
pub trait Capture: Send + Sync {
    /// This computer's screens, in the coordinates its pointer moves in.
    fn screens(&self) -> Vec<ScreenRect>;
    /// Start seeing input; each goes to `sink`, which says whether this computer gets it.
    fn start(&self, sink: Sink) -> Result<()>;
    /// Keep this computer's pointer still and its input from it (`true`), or give it back.
    fn grab(&self, on: bool);
    /// Put this computer's pointer here.
    fn warp(&self, x: i32, y: i32);
    /// Caps Lock and Num Lock, as they are here.
    fn locks(&self) -> (bool, bool);
    /// Stop seeing input.
    fn stop(&self);
    /// The sides of this computer with another computer beyond them (after start, and again
    /// when they change). Only captures that fence the edges in advance need it.
    fn sides(&self, _sides: Vec<crate::extend::geometry::Side>) {}
}

fn fake() -> bool {
    #[cfg(test)]
    if FAKE_HERE.get() {
        return true;
    }
    std::env::var("RDESK_FAKE_CAPTURE").is_ok_and(|v| v == "1")
}

#[cfg(test)]
thread_local! {
    /// A test on this thread uses the fake capture: tests never take this computer's real
    /// keyboard and mouse (nor race the capture's own tests for them).
    pub(crate) static FAKE_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The fake's one screen.
const FAKE_SCREEN: ScreenRect = ScreenRect { x: 0, y: 0, w: 1920, h: 1080 };

/// Whether this system has a capture (or the fake is on): the group can be started here.
pub fn available() -> bool {
    fake() || cfg!(any(windows, target_os = "macos", target_os = "linux"))
}

/// Whether the capture's permissions are given; asks nothing.
pub fn ready() -> Result<()> {
    if fake() {
        return Ok(());
    }
    platform::ready()
}

/// This computer's screens, in the coordinates its pointer moves in; no capture needed.
pub fn screens() -> Vec<ScreenRect> {
    if fake() {
        return vec![FAKE_SCREEN];
    }
    platform::screens()
}

/// The capture for this system; it may ask the system for its permissions, and says which
/// are missing. Takes nothing until [`Capture::start`].
pub fn open() -> Result<Box<dyn Capture>> {
    if fake() {
        return Ok(Box::new(Fake::new(vec![FAKE_SCREEN])));
    }
    platform::open()
}

/// Systems without a capture yet.
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use anyhow::{Result, anyhow};
    use rdesk_common::t;

    use super::{Capture, ScreenRect};

    fn not_here() -> anyhow::Error {
        anyhow!(t!(
            "Keyboard and mouse capture is not available on this system yet.",
            "A captura de teclado e mouse ainda não está disponível neste sistema."
        ))
    }

    pub fn ready() -> Result<()> {
        Err(not_here())
    }

    pub fn screens() -> Vec<ScreenRect> {
        vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]
    }

    pub fn open() -> Result<Box<dyn Capture>> {
        Err(not_here())
    }
}

/// What a [`Fake`] capture was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeCall {
    Grab(bool),
    Warp(i32, i32),
    Sides(Vec<crate::extend::geometry::Side>),
}

/// A capture that only sees the input it is handed ([`Fake::push`]).
pub struct Fake {
    screens: Mutex<Vec<ScreenRect>>,
    sink: Mutex<Option<Sink>>,
    calls: Mutex<Vec<FakeCall>>,
}

impl Fake {
    pub fn new(screens: Vec<ScreenRect>) -> Self {
        Fake { screens: Mutex::new(screens), sink: Mutex::new(None), calls: Mutex::new(Vec::new()) }
    }

    /// Input, as if from this computer's keyboard or mouse (`Pass` when not started).
    pub fn push(&self, ev: Local) -> Verdict {
        match self.sink.lock().unwrap().as_mut() {
            Some(sink) => sink(ev),
            None => Verdict::Pass,
        }
    }

    /// This computer's screens change (a monitor plugged in or out).
    pub fn set_screens(&self, screens: Vec<ScreenRect>) {
        *self.screens.lock().unwrap() = screens;
    }

    /// Everything it was asked to do, in order.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Capture for Fake {
    fn screens(&self) -> Vec<ScreenRect> {
        self.screens.lock().unwrap().clone()
    }
    fn start(&self, sink: Sink) -> Result<()> {
        *self.sink.lock().unwrap() = Some(sink);
        Ok(())
    }
    fn grab(&self, on: bool) {
        self.calls.lock().unwrap().push(FakeCall::Grab(on));
    }
    fn warp(&self, x: i32, y: i32) {
        self.calls.lock().unwrap().push(FakeCall::Warp(x, y));
    }
    fn locks(&self) -> (bool, bool) {
        (false, false)
    }
    fn stop(&self) {
        *self.sink.lock().unwrap() = None;
    }
    fn sides(&self, sides: Vec<crate::extend::geometry::Side>) {
        self.calls.lock().unwrap().push(FakeCall::Sides(sides));
    }
}
