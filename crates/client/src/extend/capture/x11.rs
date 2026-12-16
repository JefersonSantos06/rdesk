//! Linux on X11: this computer's keyboard and mouse, taken for the group. At home the capture
//! only watches XInput2's raw events on the root window, which every physical device sends
//! (and which are never clipped at the screen's edge), so it sees each touch and each push
//! against an edge; what an XTEST device sends (rdesk's own host, xdotool) is skipped. While
//! the pointer is away it holds X's keyboard and pointer grabs, hides the pointer and keeps it
//! parked, reading moves as offsets from the park point.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use anyhow::{Context, Result, anyhow, bail};
use rdesk_common::t;
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::Event;
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xinput::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode, GrabStatus,
    WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::decode::{Carry, Parked, edge, park_point, raw_xy, x_button, x_locks};
use super::{Capture, Local, ScreenRect, Sink};

/// One capture at a time on this computer.
static ACTIVE: AtomicBool = AtomicBool::new(false);

/// XInput2's "every device" and "every master device".
const ALL_DEVICES: u16 = 0;
const ALL_MASTERS: u16 = 1;

struct State {
    sink: Sink,
    screens: Vec<ScreenRect>,
    /// XTEST devices: what they send is injected.
    xtest: HashSet<u16>,
    /// Where the pointer waits while away.
    parked: Option<Parked>,
    /// The pointer is hidden (shown again exactly once).
    hidden: bool,
    carry: Carry,
}

/// What the capture thread and the trait's calls share.
struct Shared {
    conn: RustConnection,
    root: xproto::Window,
    /// A window of the capture's own, only to wake its thread.
    window: xproto::Window,
    state: Mutex<State>,
}

/// The capture on X11.
pub struct X11 {
    running: Mutex<Option<(Arc<Shared>, JoinHandle<()>)>>,
}

/// A connection to the X display with what the capture needs (XInput 2.2, XFIXES, RandR).
fn connect() -> Result<(RustConnection, usize)> {
    let (conn, screen) =
        RustConnection::connect(None).map_err(|e| anyhow!("{}: {e}", t!("no X display", "nenhuma tela X")))?;
    let xi = conn.xinput_xi_query_version(2, 2)?.reply().context("XInput")?;
    if (xi.major_version, xi.minor_version) < (2, 2) {
        bail!("XInput {}.{} (2.2 is needed)", xi.major_version, xi.minor_version);
    }
    if conn.extension_information(xfixes::X11_EXTENSION_NAME)?.is_none() {
        bail!("XFIXES is missing");
    }
    conn.xfixes_query_version(4, 0)?.reply().context("XFIXES")?;
    conn.randr_query_version(1, 5)?.reply().context("RandR")?;
    Ok((conn, screen))
}

/// This computer's monitors, in root-window pixels.
fn monitors(conn: &RustConnection, root: xproto::Window) -> Vec<ScreenRect> {
    let Ok(Ok(reply)) = conn.randr_get_monitors(root, true).map(|c| c.reply()) else { return vec![] };
    reply
        .monitors
        .iter()
        .map(|m| ScreenRect { x: m.x.into(), y: m.y.into(), w: m.width.into(), h: m.height.into() })
        .collect()
}

/// The slave devices that are XTEST's.
fn xtest_devices(conn: &RustConnection) -> HashSet<u16> {
    let Ok(Ok(reply)) = conn.xinput_xi_query_device(ALL_DEVICES).map(|c| c.reply()) else { return HashSet::new() };
    reply.infos.iter().filter(|d| String::from_utf8_lossy(&d.name).contains("XTEST")).map(|d| d.deviceid).collect()
}

pub fn screens() -> Vec<ScreenRect> {
    match connect() {
        Ok((conn, screen)) => monitors(&conn, conn.setup().roots[screen].root),
        Err(_) => vec![],
    }
}

pub fn open() -> Result<Box<dyn Capture>> {
    connect()?;
    Ok(Box::new(X11::new()))
}

impl X11 {
    pub fn new() -> Self {
        X11 { running: Mutex::new(None) }
    }

    fn shared(&self) -> Option<Arc<Shared>> {
        self.running.lock().unwrap().as_ref().map(|(s, _)| s.clone())
    }

    fn begin(&self, sink: Sink) -> Result<()> {
        let (conn, screen) = connect()?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id()?;
        conn.create_window(
            0,
            window,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new(),
        )?;
        let raw = xinput::XIEventMask::RAW_KEY_PRESS
            | xinput::XIEventMask::RAW_KEY_RELEASE
            | xinput::XIEventMask::RAW_BUTTON_PRESS
            | xinput::XIEventMask::RAW_BUTTON_RELEASE
            | xinput::XIEventMask::RAW_MOTION;
        conn.xinput_xi_select_events(
            root,
            &[
                xinput::EventMask { deviceid: ALL_DEVICES, mask: vec![xinput::XIEventMask::HIERARCHY] },
                xinput::EventMask { deviceid: ALL_MASTERS, mask: vec![raw] },
            ],
        )?
        .check()?;
        conn.randr_select_input(
            root,
            randr::NotifyMask::SCREEN_CHANGE | randr::NotifyMask::CRTC_CHANGE | randr::NotifyMask::OUTPUT_CHANGE,
        )?;
        let state = State {
            sink,
            screens: monitors(&conn, root),
            xtest: xtest_devices(&conn),
            parked: None,
            hidden: false,
            carry: Carry::default(),
        };
        conn.flush()?;
        let shared = Arc::new(Shared { conn, root, window, state: Mutex::new(state) });
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new().name("rdesk-capture".into()).spawn(move || run(&shared))?
        };
        *self.running.lock().unwrap() = Some((shared, thread));
        Ok(())
    }
}

impl Default for X11 {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for X11 {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Capture for X11 {
    fn screens(&self) -> Vec<ScreenRect> {
        match self.shared() {
            Some(s) => s.state.lock().unwrap().screens.clone(),
            None => screens(),
        }
    }

    fn start(&self, sink: Sink) -> Result<()> {
        if ACTIVE.swap(true, Ordering::SeqCst) {
            bail!(t!(
                "the keyboard and mouse are already being captured",
                "o teclado e o mouse já estão sendo capturados"
            ));
        }
        let r = self.begin(sink);
        if r.is_err() {
            ACTIVE.store(false, Ordering::SeqCst);
        }
        r
    }

    fn grab(&self, on: bool) {
        let Some(s) = self.shared() else { return };
        if on { grab(&s) } else { release(&s) }
    }

    /// Coming home: the pointer stops being kept at the park point first, so no park warp
    /// for a move still on its way lands after this one.
    fn warp(&self, x: i32, y: i32) {
        let Some(s) = self.shared() else { return };
        let mut st = s.state.lock().unwrap();
        st.parked = None;
        let _ = s.conn.warp_pointer(x11rb::NONE, s.root, 0, 0, 0, 0, clamp16(x), clamp16(y));
        let _ = s.conn.flush();
    }

    fn locks(&self) -> (bool, bool) {
        let Some(s) = self.shared() else { return (false, false) };
        match s.conn.query_pointer(s.root).map(|c| c.reply()) {
            Ok(Ok(p)) => x_locks(u16::from(p.mask).into()),
            _ => (false, false),
        }
    }

    fn stop(&self) {
        let Some((s, thread)) = self.running.lock().unwrap().take() else { return };
        release(&s);
        let wake = ClientMessageEvent::new(32, s.window, AtomEnum::STRING, [0u32; 5]);
        let _ = s.conn.send_event(false, s.window, EventMask::NO_EVENT, wake);
        let _ = s.conn.flush();
        let _ = thread.join();
        let _ = s.conn.destroy_window(s.window);
        let _ = s.conn.flush();
        ACTIVE.store(false, Ordering::SeqCst);
    }
}

fn clamp16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Takes the keyboard and the pointer from this computer and parks the pointer, hidden; when
/// another program holds either (an open menu, a screen locker), lets go of both and tells the
/// sink the input is lost, so the pointer comes home.
fn grab(s: &Shared) {
    let mut st = s.state.lock().unwrap();
    if st.parked.is_some() {
        return;
    }
    let events = EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
    let pointer = s
        .conn
        .grab_pointer(
            false,
            s.root,
            events,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
            x11rb::NONE,
            x11rb::NONE,
            x11rb::CURRENT_TIME,
        )
        .ok()
        .and_then(|c| c.reply().ok())
        .is_some_and(|r| r.status == GrabStatus::SUCCESS);
    let keyboard = pointer
        && s.conn
            .grab_keyboard(false, s.root, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC)
            .ok()
            .and_then(|c| c.reply().ok())
            .is_some_and(|r| r.status == GrabStatus::SUCCESS);
    if !keyboard {
        let _ = s.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
        let _ = s.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        // Done once the server has it, not when it is sent: the program that holds the
        // keyboard may try for the pointer at once.
        let _ = s.conn.sync();
        (st.sink)(Local::Lost);
        return;
    }
    if !st.hidden {
        let _ = s.conn.xfixes_hide_cursor(s.root);
        st.hidden = true;
    }
    let at = match s.conn.query_pointer(s.root).map(|c| c.reply()) {
        Ok(Ok(p)) => (i32::from(p.root_x), i32::from(p.root_y)),
        _ => (0, 0),
    };
    let park = park_point(&st.screens, at);
    let mut parked = Parked::new(park, at);
    if let Ok(c) = s.conn.warp_pointer(x11rb::NONE, s.root, 0, 0, 0, 0, clamp16(park.0), clamp16(park.1)) {
        parked.warped(c.sequence_number() as u16);
    }
    st.parked = Some(parked);
    let _ = s.conn.flush();
}

/// Gives the keyboard and the pointer back, shown.
fn release(s: &Shared) {
    let mut st = s.state.lock().unwrap();
    let _ = s.conn.ungrab_keyboard(x11rb::CURRENT_TIME);
    let _ = s.conn.ungrab_pointer(x11rb::CURRENT_TIME);
    if st.hidden {
        let _ = s.conn.xfixes_show_cursor(s.root);
        st.hidden = false;
    }
    st.parked = None;
    // Given back once the server has it, not when it is sent.
    let _ = s.conn.sync();
}

/// The capture thread: X's events until the capture's own window is woken.
fn run(s: &Shared) {
    loop {
        let Ok(ev) = s.conn.wait_for_event() else { return };
        if let Event::ClientMessage(m) = &ev
            && m.window == s.window
        {
            return;
        }
        handle(s, ev);
    }
}

fn handle(s: &Shared, ev: Event) {
    let mut guard = s.state.lock().unwrap();
    let st = &mut *guard;
    match ev {
        Event::XinputHierarchy(_) => st.xtest = xtest_devices(&s.conn),
        Event::RandrScreenChangeNotify(_) | Event::RandrNotify(_) => {
            let now = monitors(&s.conn, s.root);
            if !now.is_empty() {
                st.screens = now;
            }
        }
        // At home: the raw events of physical devices.
        Event::XinputRawKeyPress(e) | Event::XinputRawKeyRelease(e) if home(st, e.sourceid) => {
            let down = e.event_type == xinput::RAW_KEY_PRESS_EVENT;
            if let Some(key) = e.detail.checked_sub(8).and_then(crate::keys::from_evdev) {
                (st.sink)(Local::Key { key, down });
            }
        }
        Event::XinputRawButtonPress(e) | Event::XinputRawButtonRelease(e) if home(st, e.sourceid) => {
            let down = e.event_type == xinput::RAW_BUTTON_PRESS_EVENT;
            if let Some(ev) = u8::try_from(e.detail).ok().and_then(|d| x_button(d, down)) {
                (st.sink)(ev);
            }
        }
        Event::XinputRawMotion(e) if home(st, e.sourceid) => {
            let values: Vec<_> = e.axisvalues.iter().map(|v| (v.integral, v.frac)).collect();
            let (rx, ry) = raw_xy(&e.valuator_mask, &values);
            let (dx, dy) = st.carry.take(rx, ry);
            if dx != 0 || dy != 0 {
                (st.sink)(Local::Motion { dx, dy });
            }
            let sign = |v: f64| {
                if v > 0.0 {
                    1
                } else if v < 0.0 {
                    -1
                } else {
                    0
                }
            };
            if let Ok(Ok(p)) = s.conn.query_pointer(s.root).map(|c| c.reply()) {
                let at = (i32::from(p.root_x), i32::from(p.root_y));
                if let Some((side, x, y)) = edge(&st.screens, at, sign(rx), sign(ry)) {
                    (st.sink)(Local::Edge { side, x, y });
                }
            }
        }
        // Away: what the grabs bring.
        Event::MotionNotify(e) => {
            let Some(parked) = &mut st.parked else { return };
            let ((dx, dy), back) = parked.motion(e.sequence, (i32::from(e.root_x), i32::from(e.root_y)));
            if back {
                let park = parked.park();
                if let Ok(c) = s.conn.warp_pointer(x11rb::NONE, s.root, 0, 0, 0, 0, clamp16(park.0), clamp16(park.1)) {
                    parked.warped(c.sequence_number() as u16);
                }
                let _ = s.conn.flush();
            }
            if dx != 0 || dy != 0 {
                (st.sink)(Local::Motion { dx, dy });
            }
        }
        Event::KeyPress(e) | Event::KeyRelease(e) if st.parked.is_some() => {
            let down = e.response_type & 0x7f == xproto::KEY_PRESS_EVENT;
            if let Some(key) = u32::from(e.detail).checked_sub(8).and_then(crate::keys::from_evdev) {
                (st.sink)(Local::Key { key, down });
            }
        }
        Event::ButtonPress(e) | Event::ButtonRelease(e) if st.parked.is_some() => {
            let down = e.response_type & 0x7f == xproto::BUTTON_PRESS_EVENT;
            if let Some(ev) = x_button(e.detail, down) {
                (st.sink)(ev);
            }
        }
        _ => {}
    }
}

/// The sink's verdicts matter nowhere here: X has delivered at home, and the grabs keep the
/// rest while away.
///
/// A raw event to take: the pointer is home and its device is not XTEST.
fn home(st: &State, source: u16) -> bool {
    st.parked.is_none() && !st.xtest.contains(&source)
}

#[cfg(test)]
mod tests {
    use x11rb::protocol::xtest::ConnectionExt as _;

    use super::*;
    use crate::extend::coordinator::Verdict;

    /// The tests that start a capture take turns: one capture at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn recorder() -> (Sink, Arc<Mutex<Vec<Local>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        (
            Box::new(move |ev| {
                s.lock().unwrap().push(ev);
                Verdict::Pass
            }),
            seen,
        )
    }

    /// Another program on the same display.
    fn other() -> (RustConnection, xproto::Window) {
        let (conn, screen) = RustConnection::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        (conn, root)
    }

    #[test]
    #[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]
    fn screens_are_the_monitors() {
        assert!(screens().contains(&ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }), "{:?}", screens());
    }

    #[test]
    #[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]
    fn injected_input_is_not_a_touch() {
        let _turn = SERIAL.lock().unwrap();
        let c = X11::new();
        let (sink, seen) = recorder();
        c.start(sink).unwrap();
        let (o, root) = other();
        o.xtest_fake_input(xproto::MOTION_NOTIFY_EVENT, 0, x11rb::CURRENT_TIME, root, 300, 300, 0).unwrap();
        o.xtest_fake_input(xproto::KEY_PRESS_EVENT, 38, x11rb::CURRENT_TIME, root, 0, 0, 0).unwrap();
        o.xtest_fake_input(xproto::KEY_RELEASE_EVENT, 38, x11rb::CURRENT_TIME, root, 0, 0, 0).unwrap();
        o.sync().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(300));
        c.stop();
        assert_eq!(*seen.lock().unwrap(), vec![]);
    }

    #[test]
    #[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]
    fn one_capture_at_a_time_and_stopping_frees_it() {
        let _turn = SERIAL.lock().unwrap();
        let a = X11::new();
        a.start(recorder().0).unwrap();
        assert!(X11::new().start(recorder().0).is_err());
        a.stop();
        let b = X11::new();
        b.start(recorder().0).unwrap();
        b.stop();
    }

    #[test]
    #[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]
    fn grabbing_while_another_program_holds_the_keyboard_brings_the_pointer_home() {
        let _turn = SERIAL.lock().unwrap();
        let (o, root) = other();
        let held = o.grab_keyboard(false, root, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC).unwrap();
        assert_eq!(held.reply().unwrap().status, GrabStatus::SUCCESS);
        let c = X11::new();
        let (sink, seen) = recorder();
        c.start(sink).unwrap();
        c.grab(true);
        assert_eq!(*seen.lock().unwrap(), vec![Local::Lost]);
        // Nothing stayed grabbed by the capture.
        let pointer = o
            .grab_pointer(
                false,
                root,
                EventMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .unwrap();
        assert_eq!(pointer.reply().unwrap().status, GrabStatus::SUCCESS);
        o.ungrab_pointer(x11rb::CURRENT_TIME).unwrap();
        o.ungrab_keyboard(x11rb::CURRENT_TIME).unwrap();
        o.sync().unwrap();
        c.stop();
    }

    #[test]
    #[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]
    fn stopping_while_grabbed_gives_the_input_back() {
        let _turn = SERIAL.lock().unwrap();
        let c = X11::new();
        c.start(recorder().0).unwrap();
        c.grab(true);
        c.stop();
        let (o, root) = other();
        let pointer = o
            .grab_pointer(
                false,
                root,
                EventMask::NO_EVENT,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                x11rb::NONE,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            )
            .unwrap();
        assert_eq!(pointer.reply().unwrap().status, GrabStatus::SUCCESS);
        let keyboard = o.grab_keyboard(false, root, x11rb::CURRENT_TIME, GrabMode::ASYNC, GrabMode::ASYNC).unwrap();
        assert_eq!(keyboard.reply().unwrap().status, GrabStatus::SUCCESS);
        o.ungrab_pointer(x11rb::CURRENT_TIME).unwrap();
        o.ungrab_keyboard(x11rb::CURRENT_TIME).unwrap();
        o.sync().unwrap();
    }
}
