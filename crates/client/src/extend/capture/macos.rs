//! macOS: this Mac's keyboard and mouse, taken for the group by an event tap on a thread with
//! its own run loop. While the pointer is away it stays still and hidden, and moves are read
//! from the events' deltas. Events rdesk's own host posts carry [`INJECTED_MARK`] and pass
//! untouched. A password field (Secure Input) or a tap the system turned off brings the
//! pointer home.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Mutex, Once, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{Result, anyhow};
use rdesk_common::{INJECTED_MARK, t};
use rdesk_proto::{Key, MouseButton};

use super::decode::{edge, mac_button, mac_modifier_down, mac_scroll, tell_lost};
use super::{Capture, Local, ScreenRect, Sink, Verdict};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type Ref = *mut c_void;
type TapCallback = extern "C" fn(proxy: Ref, kind: u32, event: Ref, user: Ref) -> Ref;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventTapCreate(tap: u32, place: u32, options: u32, mask: u64, callback: TapCallback, user: Ref) -> Ref;
    fn CGEventTapEnable(tap: Ref, enable: bool);
    fn CGEventGetIntegerValueField(event: Ref, field: u32) -> i64;
    fn CGEventGetDoubleValueField(event: Ref, field: u32) -> f64;
    fn CGEventGetFlags(event: Ref) -> u64;
    fn CGEventGetLocation(event: Ref) -> CGPoint;
    fn CGAssociateMouseAndMouseCursorPosition(connected: i32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayHideCursor(display: u32) -> i32;
    fn CGDisplayShowCursor(display: u32) -> i32;
    fn CGWarpMouseCursorPosition(to: CGPoint) -> i32;
    fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGPreflightListenEventAccess() -> bool;
    fn CGRequestListenEventAccess() -> bool;
    // Private, as other keyboard-sharing apps use it: lets an app in the background hide the
    // pointer.
    fn _CGSDefaultConnection() -> i32;
    fn CGSSetConnectionProperty(connection: i32, target: i32, key: Ref, value: Ref) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: Ref;
    static kCFBooleanTrue: Ref;
    static kCFTypeDictionaryKeyCallBacks: [u8; 0];
    static kCFTypeDictionaryValueCallBacks: [u8; 0];
    fn CFMachPortCreateRunLoopSource(allocator: Ref, port: Ref, order: isize) -> Ref;
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopAddSource(run_loop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: Ref);
    fn CFRelease(cf: Ref);
    fn CFStringCreateWithCString(allocator: Ref, text: *const std::ffi::c_char, encoding: u32) -> Ref;
    fn CFDictionaryCreate(
        allocator: Ref,
        keys: *const Ref,
        values: *const Ref,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> Ref;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: Ref;
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: Ref) -> u8;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn IsSecureEventInputEnabled() -> u8;
}

// kCGHIDEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault.
const HID_TAP: u32 = 0;
const HEAD_INSERT: u32 = 0;
const TAP_DEFAULT: u32 = 0;
// CGEventType.
const LEFT_DOWN: u32 = 1;
const LEFT_UP: u32 = 2;
const RIGHT_DOWN: u32 = 3;
const RIGHT_UP: u32 = 4;
const MOVED: u32 = 5;
const LEFT_DRAGGED: u32 = 6;
const RIGHT_DRAGGED: u32 = 7;
const KEY_DOWN: u32 = 10;
const KEY_UP: u32 = 11;
const FLAGS_CHANGED: u32 = 12;
const SCROLL: u32 = 22;
const OTHER_DOWN: u32 = 25;
const OTHER_UP: u32 = 26;
const OTHER_DRAGGED: u32 = 27;
const DISABLED_BY_TIMEOUT: u32 = 0xFFFF_FFFE;
const DISABLED_BY_USER_INPUT: u32 = 0xFFFF_FFFF;
// CGEventField.
const BUTTON_NUMBER: u32 = 3;
const DELTA_X: u32 = 4;
const DELTA_Y: u32 = 5;
const KEYCODE: u32 = 9;
const SOURCE_USER_DATA: u32 = 42;
const SCROLL_FIXED_AXIS1: u32 = 93;
const SCROLL_FIXED_AXIS2: u32 = 94;
/// kCFStringEncodingUTF8.
const UTF8: u32 = 0x0800_0100;
/// The Caps Lock key: each press toggles, there is no "up".
const CAPS_LOCK: u16 = 0x39;
/// How often Secure Input and the screens are looked at.
const WATCH: Duration = Duration::from_millis(500);

/// One capture at a time on this Mac.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The running capture's state: the tap and the watch use it.
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The tap, to turn it back on when the system turns it off.
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

struct State {
    sink: Sink,
    screens: Vec<ScreenRect>,
    /// The pointer is away: still and hidden here.
    grabbed: bool,
    /// Bringing the pointer home for Secure Input was said (see [`tell_lost`]).
    told: bool,
}

fn permission_text() -> anyhow::Error {
    anyhow!(t!(
        "To share this Mac's keyboard and mouse, allow rdesk in System Settings > Privacy & Security > Accessibility and Input Monitoring, then start again.",
        "Para compartilhar o teclado e o mouse deste Mac, permita o rdesk em Ajustes do Sistema > Privacidade e Segurança > Acessibilidade e Monitoramento de Entrada, e comece de novo."
    ))
}

/// This Mac's displays, in points (the main display at 0,0, y down).
pub fn screens() -> Vec<ScreenRect> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: writes up to 16 ids into a local array.
    if unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
        return Vec::new();
    }
    ids[..count as usize]
        .iter()
        .map(|id| {
            // SAFETY: a display the system just listed.
            let b = unsafe { CGDisplayBounds(*id) };
            ScreenRect {
                x: b.origin.x.round() as i32,
                y: b.origin.y.round() as i32,
                w: b.size.width.round().max(1.0) as u32,
                h: b.size.height.round().max(1.0) as u32,
            }
        })
        .collect()
}

/// Whether Accessibility and Input Monitoring are given; asks nothing.
pub fn ready() -> Result<()> {
    // SAFETY: plain queries.
    let ok = unsafe { CGPreflightListenEventAccess() && AXIsProcessTrusted() != 0 };
    if ok { Ok(()) } else { Err(permission_text()) }
}

/// The capture, once its permissions are given; until then the system is asked (once per
/// process: it shows its own dialogs) and the text says what to allow.
pub fn open() -> Result<Box<dyn Capture>> {
    if ready().is_ok() {
        return Ok(Box::new(Mac::new()));
    }
    static ASK: Once = Once::new();
    ASK.call_once(|| {
        // SAFETY: the system's own permission prompts; the options dictionary is released.
        unsafe {
            CGRequestListenEventAccess();
            if AXIsProcessTrusted() == 0 {
                let keys = [kAXTrustedCheckOptionPrompt];
                let values = [kCFBooleanTrue];
                let options = CFDictionaryCreate(
                    std::ptr::null_mut(),
                    keys.as_ptr(),
                    values.as_ptr(),
                    1,
                    (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                    (&raw const kCFTypeDictionaryValueCallBacks).cast(),
                );
                AXIsProcessTrustedWithOptions(options);
                if !options.is_null() {
                    CFRelease(options);
                }
            }
        }
    });
    Err(permission_text())
}

/// The running capture's threads.
struct Threads {
    /// The tap thread's run loop, to stop it.
    run_loop: usize,
    tap: JoinHandle<()>,
    watch: JoinHandle<()>,
}

/// The capture on macOS.
pub struct Mac {
    threads: Mutex<Option<Threads>>,
    watching: std::sync::Arc<AtomicBool>,
}

impl Mac {
    pub fn new() -> Self {
        Mac { threads: Mutex::new(None), watching: std::sync::Arc::new(AtomicBool::new(false)) }
    }
}

impl Default for Mac {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Mac {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Capture for Mac {
    fn screens(&self) -> Vec<ScreenRect> {
        screens()
    }

    fn start(&self, sink: Sink) -> Result<()> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(anyhow!("the keyboard and mouse are already being captured"));
        }
        *STATE.lock().unwrap() = Some(State { sink, screens: screens(), grabbed: false, told: false });
        let (tx, rx) = mpsc::channel();
        let tap_thread = std::thread::Builder::new().name("rdesk-capture".into()).spawn(move || run(tx))?;
        let run_loop = match rx.recv() {
            Ok(Ok(run_loop)) => run_loop,
            other => {
                let _ = tap_thread.join();
                *STATE.lock().unwrap() = None;
                ACTIVE.store(false, Ordering::SeqCst);
                return Err(match other {
                    Ok(Err(e)) => e,
                    _ => anyhow!("the capture thread ended"),
                });
            }
        };
        self.watching.store(true, Ordering::SeqCst);
        let watching = self.watching.clone();
        let watch_thread = std::thread::Builder::new().name("rdesk-capture-watch".into()).spawn(move || {
            while watching.load(Ordering::SeqCst) {
                std::thread::sleep(WATCH);
                watch();
            }
        })?;
        *self.threads.lock().unwrap() = Some(Threads { run_loop, tap: tap_thread, watch: watch_thread });
        Ok(())
    }

    fn grab(&self, on: bool) {
        {
            let mut guard = STATE.lock().unwrap();
            let Some(s) = guard.as_mut() else { return };
            if s.grabbed == on {
                return;
            }
            s.grabbed = on;
        }
        // SAFETY: plain calls on the pointer; hiding and showing stay balanced (`grabbed`).
        unsafe {
            if on {
                CGAssociateMouseAndMouseCursorPosition(0);
                hide_in_background();
                CGDisplayHideCursor(CGMainDisplayID());
            } else {
                CGAssociateMouseAndMouseCursorPosition(1);
                CGDisplayShowCursor(CGMainDisplayID());
            }
        }
    }

    fn warp(&self, x: i32, y: i32) {
        let grabbed = STATE.lock().unwrap().as_ref().is_some_and(|s| s.grabbed);
        // SAFETY: plain calls on the pointer. Re-associating right after a warp lets the
        // pointer move at once (the system would hold it still for a moment).
        unsafe {
            CGWarpMouseCursorPosition(CGPoint { x: f64::from(x), y: f64::from(y) });
            if !grabbed {
                CGAssociateMouseAndMouseCursorPosition(1);
            }
        }
    }

    fn locks(&self) -> (bool, bool) {
        (crate::keys::locks().is_some_and(|l| l.caps), false)
    }

    fn stop(&self) {
        let Some(threads) = self.threads.lock().unwrap().take() else { return };
        self.grab(false);
        self.watching.store(false, Ordering::SeqCst);
        // SAFETY: the run loop of the tap's thread, alive until that thread returns.
        unsafe { CFRunLoopStop(threads.run_loop as Ref) };
        let _ = threads.tap.join();
        let _ = threads.watch.join();
        *STATE.lock().unwrap() = None;
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// Once per process: let this app hide the pointer while another app is in front.
fn hide_in_background() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a private but long-standing call; the key string is released.
        unsafe {
            let key = CFStringCreateWithCString(std::ptr::null_mut(), c"SetsCursorInBackground".as_ptr(), UTF8);
            if !key.is_null() {
                let me = _CGSDefaultConnection();
                CGSSetConnectionProperty(me, me, key, kCFBooleanTrue);
                CFRelease(key);
            }
        }
    });
}

/// The tap's thread: the tap on this thread's run loop, until [`Mac::stop`] stops it.
fn run(ready: mpsc::Sender<Result<usize>>) {
    let mask: u64 = [
        LEFT_DOWN,
        LEFT_UP,
        RIGHT_DOWN,
        RIGHT_UP,
        MOVED,
        LEFT_DRAGGED,
        RIGHT_DRAGGED,
        KEY_DOWN,
        KEY_UP,
        FLAGS_CHANGED,
        SCROLL,
        OTHER_DOWN,
        OTHER_UP,
        OTHER_DRAGGED,
    ]
    .iter()
    .fold(0, |m, t| m | (1u64 << t));
    // SAFETY: the tap and its source live on this thread until the run loop returns; the
    // callback is a function of this program.
    unsafe {
        let tap = CGEventTapCreate(HID_TAP, HEAD_INSERT, TAP_DEFAULT, mask, callback, std::ptr::null_mut());
        if tap.is_null() {
            let _ = ready.send(Err(permission_text()));
            return;
        }
        let source = CFMachPortCreateRunLoopSource(std::ptr::null_mut(), tap, 0);
        let run_loop = CFRunLoopGetCurrent();
        CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes);
        TAP.store(tap, Ordering::SeqCst);
        CGEventTapEnable(tap, true);
        let _ = ready.send(Ok(run_loop as usize));
        CFRunLoopRun();
        TAP.store(std::ptr::null_mut(), Ordering::SeqCst);
        CGEventTapEnable(tap, false);
        CFRelease(source);
        CFRelease(tap);
    }
}

/// Every [`WATCH`]: the screens as they are now, and whether a password field took the
/// keyboard (Secure Input keeps keys from every tap).
fn watch() {
    // SAFETY: a plain query.
    let secure = unsafe { IsSecureEventInputEnabled() } != 0;
    let now = screens();
    let mut guard = STATE.lock().unwrap();
    let Some(s) = guard.as_mut() else { return };
    if !now.is_empty() {
        s.screens = now;
    }
    if tell_lost(!secure, s.grabbed, &mut s.told) {
        (s.sink)(Local::Lost);
    }
}

/// What the sink says of one input (`Pass` when no capture runs).
fn verdict(ev: Local) -> Verdict {
    match STATE.lock().unwrap().as_mut() {
        Some(s) => (s.sink)(ev),
        None => Verdict::Pass,
    }
}

extern "C" fn callback(_proxy: Ref, kind: u32, event: Ref, _user: Ref) -> Ref {
    if kind == DISABLED_BY_TIMEOUT || kind == DISABLED_BY_USER_INPUT {
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            // SAFETY: the tap this capture made, alive while TAP holds it.
            unsafe { CGEventTapEnable(tap, true) };
        }
        // Something may have been missed while it was off.
        verdict(Local::Lost);
        return event;
    }
    // SAFETY: `event` is the event the tap is being shown, valid for this call.
    if unsafe { CGEventGetIntegerValueField(event, SOURCE_USER_DATA) } == INJECTED_MARK {
        return event;
    }
    // SAFETY: as above.
    match unsafe { handle(kind, event) } {
        Verdict::Swallow => std::ptr::null_mut(),
        Verdict::Pass => event,
    }
}

/// One event of the tap.
///
/// # Safety
/// `event` is the tap's event, valid for this call.
unsafe fn handle(kind: u32, event: Ref) -> Verdict {
    let field = |f| unsafe { CGEventGetIntegerValueField(event, f) };
    let button = |button, down| verdict(Local::Button { button, down });
    match kind {
        MOVED | LEFT_DRAGGED | RIGHT_DRAGGED | OTHER_DRAGGED => {
            let (dx, dy) = (field(DELTA_X) as i32, field(DELTA_Y) as i32);
            let at = unsafe { CGEventGetLocation(event) };
            motion((at.x.floor() as i32, at.y.floor() as i32), dx, dy)
        }
        LEFT_DOWN => button(MouseButton::Left, true),
        LEFT_UP => button(MouseButton::Left, false),
        RIGHT_DOWN => button(MouseButton::Right, true),
        RIGHT_UP => button(MouseButton::Right, false),
        OTHER_DOWN | OTHER_UP => match mac_button(field(BUTTON_NUMBER)) {
            Some(b) => button(b, kind == OTHER_DOWN),
            None => Verdict::Pass,
        },
        KEY_DOWN | KEY_UP => match crate::keys::from_mac_keycode(field(KEYCODE) as u16) {
            Some(key) => verdict(Local::Key { key, down: kind == KEY_DOWN }),
            None => Verdict::Pass,
        },
        FLAGS_CHANGED => {
            let code = field(KEYCODE) as u16;
            if code == CAPS_LOCK {
                // A toggle: pressed and let go over there.
                verdict(Local::Key { key: Key::CapsLock, down: true });
                return verdict(Local::Key { key: Key::CapsLock, down: false });
            }
            let flags = unsafe { CGEventGetFlags(event) };
            match (mac_modifier_down(code, flags), crate::keys::from_mac_keycode(code)) {
                (Some(down), Some(key)) => verdict(Local::Key { key, down }),
                _ => Verdict::Pass,
            }
        }
        SCROLL => {
            let (dx, dy) = unsafe {
                mac_scroll(
                    CGEventGetDoubleValueField(event, SCROLL_FIXED_AXIS1),
                    CGEventGetDoubleValueField(event, SCROLL_FIXED_AXIS2),
                )
            };
            verdict(Local::Scroll { dx, dy })
        }
        _ => Verdict::Pass,
    }
}

/// A move by (`dx`, `dy`) to `at`: while away only the move counts (the pointer is held
/// still); at home, the move and, when it leaves the screens, the edge.
fn motion(at: (i32, i32), dx: i32, dy: i32) -> Verdict {
    let mut guard = STATE.lock().unwrap();
    let Some(s) = guard.as_mut() else { return Verdict::Pass };
    if dx == 0 && dy == 0 {
        return Verdict::Pass;
    }
    let mut verdict = (s.sink)(Local::Motion { dx, dy });
    if !s.grabbed
        && let Some((side, x, y)) = edge(&s.screens, at, dx, dy)
        // A password field holds the keyboard: the pointer stays where the keys go.
        // SAFETY: a plain query.
        && unsafe { IsSecureEventInputEnabled() } == 0
    {
        verdict = (s.sink)(Local::Edge { side, x, y });
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screens_are_the_displays() {
        let s = screens();
        assert!(!s.is_empty());
        assert!(s.iter().any(|r| r.x == 0 && r.y == 0), "the main display is at 0,0");
    }

    #[test]
    fn without_permission_it_says_which() {
        if let Err(e) = ready() {
            let e = format!("{e:#}");
            assert!(e.contains("Input Monitoring") || e.contains("Monitoramento de Entrada"), "{e}");
        }
    }
}
