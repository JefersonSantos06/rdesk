//! Windows: this computer's keyboard and mouse, taken for the group by low-level hooks on a
//! thread of their own. While the pointer is away it waits, hidden, in the middle of the
//! screen it left from, and moves are read as offsets from where it is. Input another program (or
//! rdesk's own host) injects passes untouched and never counts as a touch.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;

use anyhow::{Result, anyhow};
use rdesk_proto::MouseButton;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThreadId, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION, HHOOK, HWND_TOPMOST, KBDLLHOOKSTRUCT,
    KillTimer, LLKHF_EXTENDED, LLKHF_INJECTED, LLMHF_INJECTED, LWA_ALPHA, MA_NOACTIVATE, MSG, MSLLHOOKSTRUCT,
    PostThreadMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetCursor, SetCursorPos,
    SetLayeredWindowAttributes, SetTimer, SetWindowPos, SetWindowsHookExW, ShowWindow, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_APP, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SYSKEYDOWN, WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, XBUTTON1,
};

use super::decode::{hooks_gone, park_point, repark, tell_lost, wheel, windows_move};
use super::{Capture, Local, ScreenRect, Sink, Verdict};

/// Posted to the capture thread: park the pointer (`wparam` 1) or let it go (0).
const GRAB: u32 = WM_APP + 1;
/// Posted to the capture thread: put the pointer at (`wparam`, `lparam`).
const WARP: u32 = WM_APP + 2;
/// How often the thread looks at the input desktop and the screens.
const WATCH_MS: u32 = 500;
/// The hider window's size.
const HIDER: i32 = 64;

/// One capture at a time on this computer.
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// The running capture's state: the hooks and the capture thread use it.
static STATE: Mutex<Option<State>> = Mutex::new(None);

struct State {
    sink: Sink,
    screens: Vec<ScreenRect>,
    /// Where the pointer waits while away.
    park: Option<(i32, i32)>,
    /// The system shows this computer's input to the hooks (see [`watch`]).
    shown: bool,
    /// Bringing the pointer home for that was said (see [`tell_lost`]).
    told: bool,
    /// The hooks saw a move since the last watch.
    moved: bool,
}

/// This computer's screens, in physical pixels.
pub fn screens() -> Vec<ScreenRect> {
    unsafe extern "system" fn each(m: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> i32 {
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..unsafe { std::mem::zeroed() } };
        // SAFETY: a monitor the system just named, and a sized MONITORINFO.
        if unsafe { GetMonitorInfoW(m, &mut info) } != 0 {
            let r = info.rcMonitor;
            // SAFETY: `list` is the Vec `screens` passed, alive for the call.
            let list = unsafe { &mut *(list as *mut Vec<ScreenRect>) };
            list.push(ScreenRect { x: r.left, y: r.top, w: (r.right - r.left) as u32, h: (r.bottom - r.top) as u32 });
        }
        1
    }
    let mut list: Vec<ScreenRect> = Vec::new();
    per_monitor(|| {
        // SAFETY: the callback only touches `list`, which outlives the call.
        unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &raw mut list as LPARAM) };
    });
    list
}

/// Nothing to ask for on Windows.
pub fn ready() -> Result<()> {
    Ok(())
}

pub fn open() -> Result<Box<dyn Capture>> {
    Ok(Box::new(Win::new()))
}

/// The capture on Windows.
pub struct Win {
    /// The capture thread: its id (to post to) and handle.
    thread: Mutex<Option<(u32, JoinHandle<()>)>>,
}

impl Win {
    pub fn new() -> Self {
        Win { thread: Mutex::new(None) }
    }

    fn post(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) {
        if let Some((tid, _)) = self.thread.lock().unwrap().as_ref() {
            // SAFETY: a plain message to the capture thread's queue.
            unsafe { PostThreadMessageW(*tid, msg, wparam, lparam) };
        }
    }
}

impl Default for Win {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Win {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Capture for Win {
    fn screens(&self) -> Vec<ScreenRect> {
        screens()
    }

    fn start(&self, sink: Sink) -> Result<()> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            return Err(anyhow!("the keyboard and mouse are already being captured"));
        }
        *STATE.lock().unwrap() =
            Some(State { sink, screens: screens(), park: None, shown: true, told: false, moved: false });
        let (tx, rx) = mpsc::channel();
        let handle = match std::thread::Builder::new().name("rdesk-capture".into()).spawn(move || run(tx)) {
            Ok(handle) => handle,
            Err(e) => {
                *STATE.lock().unwrap() = None;
                ACTIVE.store(false, Ordering::SeqCst);
                return Err(e.into());
            }
        };
        match rx.recv() {
            Ok(Ok(tid)) => {
                *self.thread.lock().unwrap() = Some((tid, handle));
                Ok(())
            }
            Ok(Err(e)) => {
                let _ = handle.join();
                ACTIVE.store(false, Ordering::SeqCst);
                Err(anyhow!(e))
            }
            Err(_) => {
                let _ = handle.join();
                *STATE.lock().unwrap() = None;
                ACTIVE.store(false, Ordering::SeqCst);
                Err(anyhow!("the capture thread ended"))
            }
        }
    }

    fn grab(&self, on: bool) {
        self.post(GRAB, usize::from(on), 0);
    }

    fn warp(&self, x: i32, y: i32) {
        self.post(WARP, x as isize as usize, y as isize);
    }

    fn locks(&self) -> (bool, bool) {
        crate::keys::locks().map_or((false, false), |l| (l.caps, l.num.unwrap_or(false)))
    }

    fn stop(&self) {
        let Some((tid, handle)) = self.thread.lock().unwrap().take() else { return };
        // SAFETY: a plain message to the capture thread's queue; it ends its loop.
        unsafe { PostThreadMessageW(tid, WM_QUIT, 0, 0) };
        let _ = handle.join();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

/// The capture thread: the hooks, the hider window and the watch, until `WM_QUIT`.
fn run(ready: mpsc::Sender<std::result::Result<u32, String>>) {
    // SAFETY: plain calls on this thread; the hook procedures are functions of this program.
    unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let module = GetModuleHandleW(std::ptr::null());
        let mut keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0);
        let mut mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0);
        if keyboard.is_null() || mouse.is_null() {
            let e = std::io::Error::last_os_error();
            unhook(keyboard);
            unhook(mouse);
            *STATE.lock().unwrap() = None;
            let _ = ready.send(Err(format!("keyboard and mouse hooks: {e}")));
            return;
        }
        let hider = hider_window();
        let timer = SetTimer(std::ptr::null_mut(), 0, WATCH_MS, None);
        let _ = ready.send(Ok(GetCurrentThreadId()));
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            match msg.message {
                GRAB => grab(msg.wParam != 0, hider),
                WARP => {
                    SetCursorPos(msg.wParam as isize as i32, msg.lParam as i32);
                }
                WM_TIMER if msg.hwnd.is_null() => {
                    if watch(hider) {
                        // Windows takes away hooks it found slow, without a word: put them back.
                        tracing::warn!("capture: the keyboard and mouse hooks were gone; putting them back");
                        unhook(keyboard);
                        unhook(mouse);
                        keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0);
                        mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0);
                    }
                }
                _ => {
                    DispatchMessageW(&msg);
                }
            }
        }
        KillTimer(std::ptr::null_mut(), timer);
        unhook(keyboard);
        unhook(mouse);
        if !hider.is_null() {
            DestroyWindow(hider);
        }
        *STATE.lock().unwrap() = None;
    }
}

fn unhook(h: HHOOK) {
    if !h.is_null() {
        // SAFETY: a hook this thread installed.
        unsafe { UnhookWindowsHookEx(h) };
    }
}

/// Parks the pointer, hidden, in the middle of its screen (`on`), or lets it go.
fn grab(on: bool, hider: HWND) {
    if on {
        let park = {
            let mut guard = STATE.lock().unwrap();
            let Some(s) = guard.as_mut() else { return };
            let park = park_point(&s.screens, cursor());
            s.park = Some(park);
            park
        };
        park_at(park, hider);
    } else {
        if !hider.is_null() {
            // SAFETY: this thread's window.
            unsafe { ShowWindow(hider, SW_HIDE) };
        }
        if let Some(s) = STATE.lock().unwrap().as_mut() {
            s.park = None;
        }
    }
}

/// Puts the parked pointer, and the window that hides it, on `at`.
fn park_at(at: (i32, i32), hider: HWND) {
    // SAFETY: plain calls; `hider` is this thread's window (or null, then skipped).
    unsafe {
        SetCursorPos(at.0, at.1);
        if !hider.is_null() {
            SetWindowPos(
                hider,
                HWND_TOPMOST,
                at.0 - HIDER / 2,
                at.1 - HIDER / 2,
                HIDER,
                HIDER,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

/// Every [`WATCH_MS`]: the screens as they are now; whether the system still shows this
/// computer's input (the lock screen and UAC prompts are on another desktop; keys to an
/// administrator's window never reach the hooks); the parked pointer kept on its point.
/// Returns whether the hooks are gone.
fn watch(hider: HWND) -> bool {
    let shown = input_desktop_is_default() && !foreground_is_elevated();
    let now = screens();
    let at = cursor();
    let (gone, again) = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return false };
        if !now.is_empty() {
            s.screens = now;
        }
        s.shown = shown;
        if tell_lost(shown, s.park.is_some(), &mut s.told) {
            (s.sink)(Local::Lost);
        }
        let gone = shown && hooks_gone(s.park, at, s.moved);
        s.moved = false;
        let again = if shown { s.park.and_then(|p| repark(&s.screens, p, at)) } else { None };
        if let Some(p) = again {
            s.park = Some(p);
        }
        (gone, again)
    };
    if let Some(p) = again {
        park_at(p, hider);
    }
    gone
}

/// Whether the window in front belongs to a program running as administrator while this one
/// does not: Windows keeps its keys from this program's hooks.
fn foreground_is_elevated() -> bool {
    fn elevated(process: HANDLE) -> Option<bool> {
        // SAFETY: the token is opened and closed here; the answer is read into a local.
        unsafe {
            let mut token = std::ptr::null_mut();
            if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
            let mut len = 0;
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                (&raw mut e).cast(),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            CloseHandle(token);
            (ok != 0).then_some(e.TokenIsElevated != 0)
        }
    }
    // SAFETY: plain queries; the process is opened and closed here.
    unsafe {
        if elevated(GetCurrentProcess()) != Some(false) {
            return false;
        }
        let window = GetForegroundWindow();
        if window.is_null() {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            // Not even this much is allowed: a protected or elevated program.
            return true;
        }
        let out = elevated(process) == Some(true);
        CloseHandle(process);
        out
    }
}

fn input_desktop_is_default() -> bool {
    // SAFETY: the desktop is opened and closed here; the name is read into a local buffer.
    unsafe {
        let desk = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
        if desk.is_null() {
            // Not ours to open: the secure desktop (lock screen, UAC).
            return false;
        }
        let mut name = [0u16; 64];
        let mut needed = 0;
        let ok =
            GetUserObjectInformationW(desk, UOI_NAME, name.as_mut_ptr().cast(), size_of_val(&name) as u32, &mut needed);
        CloseDesktop(desk);
        let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        ok != 0 && String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
    }
}

/// A small, nearly transparent, topmost window that never takes focus: while it is under the
/// parked pointer, the pointer is not drawn.
fn hider_window() -> HWND {
    unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_SETCURSOR => {
                // SAFETY: no cursor: the pointer is hidden over this window.
                unsafe { SetCursor(std::ptr::null_mut()) };
                1
            }
            WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
            // SAFETY: the default handling of this window's other messages.
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }
    let class: Vec<u16> = "rdesk-capture-hider\0".encode_utf16().collect();
    // SAFETY: the class name lives through both calls; registering twice fails harmlessly.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class.as_ptr(),
            std::ptr::null(),
            WS_POPUP,
            0,
            0,
            HIDER,
            HIDER,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            module,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            tracing::warn!("capture: the pointer cannot be hidden: {}", std::io::Error::last_os_error());
        } else {
            SetLayeredWindowAttributes(hwnd, 0, 1, LWA_ALPHA);
        }
        hwnd
    }
}

/// Where the pointer is (in the calling thread's DPI mode).
fn cursor() -> (i32, i32) {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: writes a local POINT.
    unsafe { GetCursorPos(&mut p) };
    (p.x, p.y)
}

/// `f` with this thread in per-monitor DPI mode (physical pixels), as the hooks report.
fn per_monitor<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: sets and restores this thread's DPI mode.
    let old = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let out = f();
    if !old.is_null() {
        // SAFETY: the mode this thread had.
        unsafe { SetThreadDpiAwarenessContext(old) };
    }
    out
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to the key's KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        if k.flags & LLKHF_INJECTED == 0
            && let Some(key) = crate::keys::from_windows_scan(k.scanCode, k.flags & LLKHF_EXTENDED != 0)
        {
            let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            if verdict(Local::Key { key, down }) == Verdict::Swallow {
                return 1;
            }
        }
    }
    // SAFETY: passing the key on, as every hook must when it does not take it.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, `lparam` points to the event's MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 && mouse(wparam as u32, m) == Verdict::Swallow {
            return 1;
        }
    }
    // SAFETY: passing the event on, as every hook must when it does not take it.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// What the sink says of one input (`Pass` when no capture runs).
fn verdict(ev: Local) -> Verdict {
    match STATE.lock().unwrap().as_mut() {
        Some(s) => (s.sink)(ev),
        None => Verdict::Pass,
    }
}

fn mouse(msg: u32, m: &MSLLHOOKSTRUCT) -> Verdict {
    let high = (m.mouseData >> 16) as u16;
    let button = |button, down| verdict(Local::Button { button, down });
    match msg {
        WM_MOUSEMOVE => motion((m.pt.x, m.pt.y)),
        WM_LBUTTONDOWN => button(MouseButton::Left, true),
        WM_LBUTTONUP => button(MouseButton::Left, false),
        WM_RBUTTONDOWN => button(MouseButton::Right, true),
        WM_RBUTTONUP => button(MouseButton::Right, false),
        WM_MBUTTONDOWN => button(MouseButton::Middle, true),
        WM_MBUTTONUP => button(MouseButton::Middle, false),
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let which = if high == XBUTTON1 { MouseButton::Back } else { MouseButton::Forward };
            button(which, msg == WM_XBUTTONDOWN)
        }
        WM_MOUSEWHEEL => verdict(Local::Scroll { dx: 0.0, dy: wheel(high as i16) }),
        WM_MOUSEHWHEEL => verdict(Local::Scroll { dx: wheel(high as i16), dy: 0.0 }),
        _ => Verdict::Pass,
    }
}

/// A move to `pt`, measured from where the pointer is as it arrives (a low-level hook runs
/// before the pointer moves), so a pointer something else moved still moves by the person's
/// hand: see [`windows_move`].
fn motion(pt: (i32, i32)) -> Verdict {
    let from = cursor();
    let mut guard = STATE.lock().unwrap();
    let Some(s) = guard.as_mut() else { return Verdict::Pass };
    s.moved = true;
    let mut verdict = if s.park.is_some() { Verdict::Swallow } else { Verdict::Pass };
    for ev in windows_move(&s.screens, s.park, pt, from, s.shown) {
        verdict = (s.sink)(ev);
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that start a capture take turns: one capture at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn screens_are_the_monitors() {
        let s = screens();
        assert!(!s.is_empty());
        assert!(s.iter().any(|r| r.x == 0 && r.y == 0), "the primary monitor is at 0,0");
    }

    #[test]
    fn one_capture_at_a_time_and_stopping_frees_it() {
        let _turn = SERIAL.lock().unwrap();
        let a = Win::new();
        a.start(Box::new(|_| Verdict::Pass)).unwrap();
        assert!(Win::new().start(Box::new(|_| Verdict::Pass)).is_err());
        a.stop();
        let b = Win::new();
        b.start(Box::new(|_| Verdict::Pass)).unwrap();
        b.stop();
    }

    #[test]
    fn stopping_while_grabbed_gives_the_pointer_back() {
        let _turn = SERIAL.lock().unwrap();
        let before = per_monitor(cursor);
        let c = Win::new();
        c.start(Box::new(|_| Verdict::Pass)).unwrap();
        c.grab(true);
        c.stop();
        // Hooks gone and the hider window destroyed: a new capture starts and the state is empty.
        assert!(STATE.lock().unwrap().is_none());
        assert!(!ACTIVE.load(Ordering::SeqCst));
        // The test parked the real pointer: put it back where the person left it.
        per_monitor(|| unsafe { SetCursorPos(before.0, before.1) });
    }
}
