//! This computer's keyboard and mouse, taken while a group runs. The real captures come per
//! system later; until then only a fake, for tests and development.

use std::sync::Mutex;

use anyhow::{Result, anyhow};
use rdesk_common::t;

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
}

/// The capture for this system.
pub fn open() -> Result<Box<dyn Capture>> {
    if std::env::var("RDESK_FAKE_CAPTURE").is_ok_and(|v| v == "1") {
        return Ok(Box::new(Fake::new(vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }])));
    }
    Err(anyhow!(t!(
        "Keyboard and mouse capture is not available on this system yet.",
        "A captura de teclado e mouse ainda não está disponível neste sistema."
    )))
}

/// Whether [`open`] would give a capture here.
pub fn available() -> bool {
    open().is_ok()
}

/// What a [`Fake`] capture was asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeCall {
    Grab(bool),
    Warp(i32, i32),
}

/// A capture that only sees the input it is handed ([`Fake::push`]).
pub struct Fake {
    screens: Vec<ScreenRect>,
    sink: Mutex<Option<Sink>>,
    calls: Mutex<Vec<FakeCall>>,
}

impl Fake {
    pub fn new(screens: Vec<ScreenRect>) -> Self {
        Fake { screens, sink: Mutex::new(None), calls: Mutex::new(Vec::new()) }
    }

    /// Input, as if from this computer's keyboard or mouse (`Pass` when not started).
    pub fn push(&self, ev: Local) -> Verdict {
        match self.sink.lock().unwrap().as_mut() {
            Some(sink) => sink(ev),
            None => Verdict::Pass,
        }
    }

    /// Everything it was asked to do, in order.
    pub fn calls(&self) -> Vec<FakeCall> {
        self.calls.lock().unwrap().clone()
    }
}

impl Capture for Fake {
    fn screens(&self) -> Vec<ScreenRect> {
        self.screens.clone()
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
}
