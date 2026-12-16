//! What the systems' input readings mean, the same everywhere: where the pointer leaves this
//! computer's screens, wheels, buttons and Mac modifiers. No system calls here.

use rdesk_proto::MouseButton;

use crate::extend::coordinator::Local;
use crate::extend::geometry::{ScreenRect, Side};

/// Whether a pointer move at home leaves this computer's screens, and where: `at` is where the
/// system says the pointer now is (clipped to the screens or not), `(dx, dy)` the move. On the
/// outermost pixel of a side and moving out of it is an edge, so a system that clips the
/// pointer before telling still crosses. Returns the side and `at` clamped onto the screen.
pub fn edge(screens: &[ScreenRect], at: (i32, i32), dx: i32, dy: i32) -> Option<(Side, i32, i32)> {
    let inside = |p: (i32, i32)| screens.iter().any(|r| holds(r, p));
    let (horizontal, vertical, screen) = match screens.iter().find(|r| holds(r, at)) {
        Some(r) => {
            let (right, bottom) = (r.x + r.w as i32 - 1, r.y + r.h as i32 - 1);
            let h = if dx < 0 && at.0 == r.x && !inside((at.0 - 1, at.1)) {
                Some(Side::Left)
            } else if dx > 0 && at.0 == right && !inside((at.0 + 1, at.1)) {
                Some(Side::Right)
            } else {
                None
            };
            let v = if dy < 0 && at.1 == r.y && !inside((at.0, at.1 - 1)) {
                Some(Side::Top)
            } else if dy > 0 && at.1 == bottom && !inside((at.0, at.1 + 1)) {
                Some(Side::Bottom)
            } else {
                None
            };
            (h, v, r)
        }
        None => {
            // Past every screen: the side of the screen it came from that it went past.
            let from = (at.0 - dx, at.1 - dy);
            let r = screens.iter().find(|r| holds(r, from)).or_else(|| nearest(screens, at))?;
            let (right, bottom) = (r.x + r.w as i32 - 1, r.y + r.h as i32 - 1);
            let h = if at.0 < r.x {
                Some(Side::Left)
            } else if at.0 > right {
                Some(Side::Right)
            } else {
                None
            };
            let v = if at.1 < r.y {
                Some(Side::Top)
            } else if at.1 > bottom {
                Some(Side::Bottom)
            } else {
                None
            };
            (h, v, r)
        }
    };
    // A corner: the bigger move decides (horizontal on a tie).
    let side = match (horizontal, vertical) {
        (Some(h), Some(v)) => Some(if dx.unsigned_abs() >= dy.unsigned_abs() { h } else { v }),
        (h, v) => h.or(v),
    }?;
    let x = at.0.clamp(screen.x, screen.x + screen.w as i32 - 1);
    let y = at.1.clamp(screen.y, screen.y + screen.h as i32 - 1);
    Some((side, x, y))
}

/// Where the pointer waits while it is away: the middle of the screen it left from (or of the
/// nearest one), so moves in every direction can be read from it.
pub fn park_point(screens: &[ScreenRect], at: (i32, i32)) -> (i32, i32) {
    match screens.iter().find(|r| holds(r, at)).or_else(|| nearest(screens, at)) {
        Some(r) => (r.x + (r.w / 2) as i32, r.y + (r.h / 2) as i32),
        None => at,
    }
}

/// A Windows wheel reading (120 a notch) in notches.
pub fn wheel(delta: i16) -> f32 {
    f32::from(delta) / 120.0
}

/// For a Mac "flags changed" event: whether the modifier key `keycode` is down now, read from
/// the flags' left/right bits (`None`: not a modifier held like that, e.g. Caps Lock or Fn).
pub fn mac_modifier_down(keycode: u16, flags: u64) -> Option<bool> {
    let bit: u64 = match keycode {
        0x3B => 0x1,    // left Control
        0x3E => 0x2000, // right Control
        0x38 => 0x2,    // left Shift
        0x3C => 0x4,    // right Shift
        0x37 => 0x8,    // left Command
        0x36 => 0x10,   // right Command
        0x3A => 0x20,   // left Option
        0x3D => 0x40,   // right Option
        _ => return None,
    };
    Some(flags & bit != 0)
}

/// A Mac mouse button number.
pub fn mac_button(number: i64) -> Option<MouseButton> {
    match number {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Right),
        2 => Some(MouseButton::Middle),
        3 => Some(MouseButton::Back),
        4 => Some(MouseButton::Forward),
        _ => None,
    }
}

/// A Mac scroll in lines (`axis1`: positive up; `axis2`: positive left) as the protocol's
/// notches (positive up and right): `(dx, dy)`.
pub fn mac_scroll(axis1: f64, axis2: f64) -> (f32, f32) {
    (-axis2 as f32, axis1 as f32)
}

/// Whether to bring the pointer home now because the system hides this computer's input
/// from rdesk (`shown` false: a password field, the lock screen, an administrator's window):
/// once each time the pointer is away while it is hidden. `told` remembers it was said.
pub fn tell_lost(shown: bool, away: bool, told: &mut bool) -> bool {
    if shown || !away {
        *told = false;
        return false;
    }
    !std::mem::replace(told, true)
}

/// A Windows move to `pt`, the pointer being at `from` (where it really is as the move
/// arrives). Parked away, only the move. At home, the move and, when it leaves the screens or
/// pushes against the one outer side it rests on (Windows may have clipped it already), that
/// edge, unless the system hides this computer's input (`shown` false), when it stays here.
pub fn windows_move(
    screens: &[ScreenRect],
    park: Option<(i32, i32)>,
    pt: (i32, i32),
    from: (i32, i32),
    shown: bool,
) -> Vec<Local> {
    let (dx, dy) = (pt.0 - from.0, pt.1 - from.1);
    let moved = dx != 0 || dy != 0;
    let mut out = Vec::new();
    if moved {
        out.push(Local::Motion { dx, dy });
    }
    if park.is_some() || !shown {
        return out;
    }
    let found = if moved { edge(screens, pt, dx, dy) } else { resting(screens, pt) };
    if let Some((side, x, y)) = found {
        out.push(Local::Edge { side, x, y });
    }
    out
}

/// The one outer side a pointer at `at` rests on (none in a corner or between screens).
fn resting(screens: &[ScreenRect], at: (i32, i32)) -> Option<(Side, i32, i32)> {
    let r = screens.iter().find(|r| holds(r, at))?;
    let open = |p: (i32, i32)| !screens.iter().any(|s| holds(s, p));
    let (x, y) = at;
    let sides = [
        (Side::Left, x == r.x && open((x - 1, y))),
        (Side::Right, i64::from(x) == i64::from(r.x) + i64::from(r.w) - 1 && open((x + 1, y))),
        (Side::Top, y == r.y && open((x, y - 1))),
        (Side::Bottom, i64::from(y) == i64::from(r.y) + i64::from(r.h) - 1 && open((x, y + 1))),
    ];
    let mut on = sides.iter().filter(|(_, on)| *on).map(|(side, _)| *side);
    match (on.next(), on.next()) {
        (Some(side), None) => Some((side, x, y)),
        _ => None,
    }
}

/// Where to park a parked pointer again, now at `at`: back on `park` if something moved it,
/// or in the middle of a screen if `park`'s screen is gone; `None` when it is where it should be.
pub fn repark(screens: &[ScreenRect], park: (i32, i32), at: (i32, i32)) -> Option<(i32, i32)> {
    if screens.is_empty() {
        return None;
    }
    if !screens.iter().any(|r| holds(r, park)) {
        return Some(park_point(screens, at));
    }
    (at != park).then_some(park)
}

/// Whether Windows took the hooks away: the pointer, parked, moved (it is at `at`) while the
/// hooks saw no move (`moved` false), so nothing held it.
pub fn hooks_gone(park: Option<(i32, i32)>, at: (i32, i32), moved: bool) -> bool {
    park.is_some_and(|p| p != at) && !moved
}

/// An X button number (core and XInput2): 1 left, 2 middle, 3 right, 8 back, 9 forward; a
/// press of 4/5/6/7 is one notch of scroll up/down/left/right (their releases mean nothing).
pub fn x_button(detail: u8, down: bool) -> Option<Local> {
    let button = |button| Some(Local::Button { button, down });
    let notch = |dx, dy| down.then_some(Local::Scroll { dx, dy });
    match detail {
        1 => button(MouseButton::Left),
        2 => button(MouseButton::Middle),
        3 => button(MouseButton::Right),
        8 => button(MouseButton::Back),
        9 => button(MouseButton::Forward),
        4 => notch(0.0, 1.0),
        5 => notch(0.0, -1.0),
        6 => notch(-1.0, 0.0),
        7 => notch(1.0, 0.0),
        _ => None,
    }
}

/// A Linux button code (libei gives these): `BTN_LEFT` … `BTN_EXTRA`.
pub fn evdev_button(code: u32, down: bool) -> Option<Local> {
    let button = match code {
        0x110 => MouseButton::Left,
        0x111 => MouseButton::Right,
        0x112 => MouseButton::Middle,
        0x113 => MouseButton::Back,
        0x114 => MouseButton::Forward,
        _ => return None,
    };
    Some(Local::Button { button, down })
}

/// Caps Lock and Num Lock from X's modifier mask (`LockMask`, `Mod2Mask`); libei's locked
/// modifiers use the same bits.
pub fn x_locks(mask: u32) -> (bool, bool) {
    (mask & 0x2 != 0, mask & 0x10 != 0)
}

/// Valuators 0 and 1 (x and y) of an XInput2 raw event: `mask` says which valuators are set,
/// `values` are theirs in order, as X's fixed point (integral, fraction of 2^32).
pub fn raw_xy(mask: &[u32], values: &[(i32, u32)]) -> (f64, f64) {
    let mut values = values.iter();
    let mut xy = (0.0, 0.0);
    for n in 0..2 {
        let set = mask.first().is_some_and(|m| m & (1 << n) != 0);
        if !set {
            continue;
        }
        let Some((integral, frac)) = values.next() else { break };
        let v = f64::from(*integral) + f64::from(*frac) / 4_294_967_296.0;
        if n == 0 {
            xy.0 = v;
        } else {
            xy.1 = v;
        }
    }
    xy
}

/// Moves in fractions of a pixel, given in whole pixels: what is left waits for the next.
#[derive(Debug, Default)]
pub struct Carry {
    x: f64,
    y: f64,
}

impl Carry {
    /// Whole pixels of the move so far, truncated toward zero; the rest is kept.
    pub fn take(&mut self, dx: f64, dy: f64) -> (i32, i32) {
        self.x += dx;
        self.y += dy;
        let (x, y) = (self.x.trunc(), self.y.trunc());
        self.x -= x;
        self.y -= y;
        (x as i32, y as i32)
    }
}

/// A smooth scroll's pixels in one notch.
pub const SCROLL_PX: f32 = 15.0;

/// libei's wheel: 120 a notch, positive down and right (here positive is up).
pub fn ei_scroll_discrete(dx: i32, dy: i32) -> Local {
    Local::Scroll { dx: dx as f32 / 120.0, dy: -(dy as f32) / 120.0 }
}

/// libei's smooth scroll, in pixels ([`SCROLL_PX`] a notch).
pub fn ei_scroll(dx: f32, dy: f32) -> Local {
    Local::Scroll { dx: dx / SCROLL_PX, dy: -dy / SCROLL_PX }
}

/// A pointer barrier of the input-capture portal: the side of this computer it stands on and
/// its line (x1, y1, x2, y2), ends included.
pub type Barrier = (Side, (i32, i32, i32, i32));

/// Barriers on every outer stretch of the zones' sides (the portal's rule: the right and bottom
/// lines lie just past the zone). A side touching another zone keeps only the stretches that
/// touch none. By zone, then left, right, top, bottom; barrier id is the index + 1.
pub fn barriers(zones: &[ScreenRect]) -> Vec<Barrier> {
    let end = |at: i32, len: u32| (i64::from(at) + i64::from(len) - 1) as i32;
    let mut out = Vec::new();
    for (i, z) in zones.iter().enumerate() {
        let others = || zones.iter().enumerate().filter(move |(j, _)| *j != i).map(|(_, o)| o);
        let (x0, x1, y0, y1) = (z.x, end(z.x, z.w), z.y, end(z.y, z.h));
        let (right, bottom) = (x1 + 1, y1 + 1);
        let vertical = |line: i32, touches: &dyn Fn(&ScreenRect) -> bool| {
            let cut: Vec<_> = others().filter(|o| touches(o)).map(|o| (o.y, end(o.y, o.h))).collect();
            open(y0, y1, &cut).into_iter().map(move |(a, b)| (line, a, line, b)).collect::<Vec<_>>()
        };
        let horizontal = |line: i32, touches: &dyn Fn(&ScreenRect) -> bool| {
            let cut: Vec<_> = others().filter(|o| touches(o)).map(|o| (o.x, end(o.x, o.w))).collect();
            open(x0, x1, &cut).into_iter().map(move |(a, b)| (a, line, b, line)).collect::<Vec<_>>()
        };
        let sides = [
            (Side::Left, vertical(x0, &|o| end(o.x, o.w) + 1 == x0)),
            (Side::Right, vertical(right, &|o| o.x == right)),
            (Side::Top, horizontal(y0, &|o| end(o.y, o.h) + 1 == y0)),
            (Side::Bottom, horizontal(bottom, &|o| o.y == bottom)),
        ];
        for (side, lines) in sides {
            out.extend(lines.into_iter().map(|l| (side, l)));
        }
    }
    out
}

/// What is left of `a..=b` once every `cut` interval is taken out, ascending.
fn open(a: i32, b: i32, cut: &[(i32, i32)]) -> Vec<(i32, i32)> {
    let mut left = vec![(a, b)];
    for &(c0, c1) in cut {
        left = left
            .into_iter()
            .flat_map(|(s, e)| {
                if c1 < s || c0 > e {
                    return vec![(s, e)];
                }
                let mut parts = Vec::new();
                if c0 > s {
                    parts.push((s, c0 - 1));
                }
                if c1 < e {
                    parts.push((c1 + 1, e));
                }
                parts
            })
            .collect();
    }
    left
}

/// The push an activation of barrier `id` was: its side, and where the pointer was, rounded
/// onto this computer's side of the line and kept on the barrier's stretch.
pub fn edge_at(barriers: &[Barrier], id: u32, at: (f32, f32)) -> Option<(Side, i32, i32)> {
    let (side, (x1, y1, x2, y2)) = *barriers.get((id as usize).checked_sub(1)?)?;
    let (x, y) = (at.0.round() as i32, at.1.round() as i32);
    Some(match side {
        Side::Left => (side, x1, y.clamp(y1, y2)),
        Side::Right => (side, x1 - 1, y.clamp(y1, y2)),
        Side::Top => (side, x.clamp(x1, x2), y1),
        Side::Bottom => (side, x.clamp(x1, x2), y1 - 1),
    })
}

/// Whether this is a Wayland session, as the host decides it: `RDESK_WAYLAND` ("0" or "1")
/// wins, then `XDG_SESSION_TYPE` "wayland" or a `WAYLAND_DISPLAY`.
pub fn wayland_session(forced: Option<&str>, session_type: Option<&str>, display: Option<&str>) -> bool {
    match forced {
        Some("0") => false,
        Some("1") => true,
        _ => session_type == Some("wayland") || display.is_some_and(|d| !d.is_empty()),
    }
}

/// The pointer held at a park point while away, read from X's motion events. An event's
/// `sequence` is the last request the server had handled when it made it, so a move made
/// before the server handled the park warp counts from where the pointer was, not from the
/// park point; one warp at a time.
#[derive(Debug, Clone)]
pub struct Parked {
    park: (i32, i32),
    /// Where the last event put the pointer.
    last: (i32, i32),
    /// The park warp the server may not have handled yet.
    pending: Option<u16>,
}

impl Parked {
    /// The pointer at `at`, about to be warped to `park`.
    pub fn new(park: (i32, i32), at: (i32, i32)) -> Self {
        Parked { park, last: at, pending: None }
    }

    pub fn park(&self) -> (i32, i32) {
        self.park
    }

    /// A warp to the park point was sent as request `sequence`.
    pub fn warped(&mut self, sequence: u16) {
        self.pending = Some(sequence);
    }

    /// A motion event: how far the pointer moved, and whether to warp it back to the park.
    pub fn motion(&mut self, sequence: u16, at: (i32, i32)) -> ((i32, i32), bool) {
        if let Some(w) = self.pending
            && sequence.wrapping_sub(w) as i16 >= 0
        {
            // The warp is done: the pointer went to the park point first.
            self.pending = None;
            self.last = self.park;
        }
        let moved = (at.0 - self.last.0, at.1 - self.last.1);
        self.last = at;
        (moved, self.pending.is_none() && at != self.park)
    }
}

fn holds(r: &ScreenRect, p: (i32, i32)) -> bool {
    p.0 >= r.x
        && p.1 >= r.y
        && i64::from(p.0) < i64::from(r.x) + i64::from(r.w)
        && i64::from(p.1) < i64::from(r.y) + i64::from(r.h)
}

fn nearest(screens: &[ScreenRect], p: (i32, i32)) -> Option<&ScreenRect> {
    screens.iter().min_by_key(|r| {
        let dx = (r.x - p.0).max(p.0 - (r.x + r.w as i32 - 1)).max(0);
        let dy = (r.y - p.1).max(p.1 - (r.y + r.h as i32 - 1)).max(0);
        i64::from(dx) + i64::from(dy)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: [ScreenRect; 1] = [ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];

    #[test]
    fn an_edge_pixel_moving_out_is_an_edge() {
        assert_eq!(edge(&ONE, (0, 500), -3, 0), Some((Side::Left, 0, 500)));
        assert_eq!(edge(&ONE, (1919, 10), 2, 0), Some((Side::Right, 1919, 10)));
        assert_eq!(edge(&ONE, (700, 1079), 0, 5), Some((Side::Bottom, 700, 1079)));
    }

    #[test]
    fn moving_along_an_edge_is_no_edge() {
        assert_eq!(edge(&ONE, (0, 500), 0, 4), None);
        assert_eq!(edge(&ONE, (0, 500), 3, 0), None);
        assert_eq!(edge(&ONE, (5, 500), -3, 0), None);
    }

    #[test]
    fn past_the_screen_is_an_edge() {
        assert_eq!(edge(&ONE, (-7, 500), -7, 0), Some((Side::Left, 0, 500)));
        assert_eq!(edge(&ONE, (900, -2), 1, -9), Some((Side::Top, 900, 0)));
    }

    #[test]
    fn between_this_computers_monitors_is_no_edge() {
        let two = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
        assert_eq!(edge(&two, (0, 500), -3, 0), None);
        assert_eq!(edge(&two, (-1920, 500), -3, 0), Some((Side::Left, -1920, 500)));
    }

    #[test]
    fn a_gap_beside_a_smaller_monitor_is_an_edge() {
        let ragged = [ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 1920, y: 0, w: 1280, h: 720 }];
        assert_eq!(edge(&ragged, (1919, 900), 4, 0), Some((Side::Right, 1919, 900)));
        assert_eq!(edge(&ragged, (1919, 300), 4, 0), None);
    }

    #[test]
    fn a_corner_goes_by_the_bigger_move() {
        assert_eq!(edge(&ONE, (0, 0), -2, -5), Some((Side::Top, 0, 0)));
        assert_eq!(edge(&ONE, (0, 0), -3, -3), Some((Side::Left, 0, 0)));
    }

    #[test]
    fn the_pointer_parks_in_the_middle_of_its_screen() {
        let two = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
        assert_eq!(park_point(&two, (-1920, 10)), (-960, 540));
        assert_eq!(park_point(&two, (5000, 10)), (960, 540));
    }

    #[test]
    fn wheels_and_buttons() {
        assert_eq!(wheel(120), 1.0);
        assert_eq!(wheel(-60), -0.5);
        assert_eq!(mac_button(0), Some(MouseButton::Left));
        assert_eq!(mac_button(2), Some(MouseButton::Middle));
        assert_eq!(mac_button(4), Some(MouseButton::Forward));
        assert_eq!(mac_button(9), None);
        // Positive Axis1: up; positive Axis2: left (the protocol's dx is positive to the right).
        assert_eq!(mac_scroll(1.5, 2.0), (-2.0, 1.5));
    }

    #[test]
    fn mac_modifiers_by_side() {
        const SHIFT: u64 = 0x2_0000;
        assert_eq!(mac_modifier_down(0x38, SHIFT | 0x2), Some(true), "left Shift down");
        assert_eq!(mac_modifier_down(0x38, SHIFT | 0x4), Some(false), "left let go, right still held");
        assert_eq!(mac_modifier_down(0x36, 0x10_0000 | 0x10), Some(true), "right Cmd");
        assert_eq!(mac_modifier_down(0x3E, 0), Some(false), "right Control up");
        assert_eq!(mac_modifier_down(0x39, 0x1_0000), None, "Caps Lock is a press, not a hold");
    }

    #[test]
    fn hidden_input_brings_the_pointer_home_each_time_it_is_away() {
        let mut told = false;
        // Hidden at home: nothing to bring back (crossing is refused instead).
        assert!(!tell_lost(false, false, &mut told));
        // Away while hidden (it crossed before the watch saw it): brought home, once.
        assert!(tell_lost(false, true, &mut told));
        assert!(!tell_lost(false, true, &mut told));
        assert!(!tell_lost(false, false, &mut told));
        // Away again, still hidden: again.
        assert!(tell_lost(false, true, &mut told));
        assert!(!tell_lost(true, true, &mut told));
        assert!(tell_lost(false, true, &mut told));
    }

    #[test]
    fn a_parked_pointer_moves_by_where_it_really_is() {
        // Something moved the parked pointer (a monitor unplugged, the lock screen): the move
        // is still read from where the pointer is, not from the park point.
        assert_eq!(
            windows_move(&ONE, Some((960, 540)), (103, 100), (100, 100), true),
            vec![Local::Motion { dx: 3, dy: 0 }]
        );
        assert_eq!(windows_move(&ONE, Some((960, 540)), (960, 540), (960, 540), true), vec![]);
    }

    #[test]
    fn a_pointer_resting_on_an_edge_and_pushed_crosses() {
        // Windows clipped the push: the move goes nowhere, on the left edge.
        assert_eq!(
            windows_move(&ONE, None, (0, 500), (0, 500), true),
            vec![Local::Edge { side: Side::Left, x: 0, y: 500 }]
        );
        // In a corner it is not known which way: nothing.
        assert_eq!(windows_move(&ONE, None, (0, 0), (0, 0), true), vec![]);
        // Between this computer's monitors there is no edge.
        let two = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
        assert_eq!(windows_move(&two, None, (0, 500), (0, 500), true), vec![]);
    }

    #[test]
    fn a_move_at_home_and_past_the_edge() {
        assert_eq!(windows_move(&ONE, None, (12, 10), (10, 10), true), vec![Local::Motion { dx: 2, dy: 0 }]);
        assert_eq!(
            windows_move(&ONE, None, (-3, 500), (0, 500), true),
            vec![Local::Motion { dx: -3, dy: 0 }, Local::Edge { side: Side::Left, x: 0, y: 500 }]
        );
        // While the system hides this computer's input, the pointer does not cross.
        assert_eq!(windows_move(&ONE, None, (-3, 500), (0, 500), false), vec![Local::Motion { dx: -3, dy: 0 }]);
        assert_eq!(windows_move(&ONE, None, (0, 500), (0, 500), false), vec![]);
    }

    #[test]
    fn a_parked_pointer_that_moved_unseen_means_the_hooks_are_gone() {
        assert!(!hooks_gone(None, (5, 5), false));
        assert!(!hooks_gone(Some((960, 540)), (960, 540), false));
        // The hooks saw the moves (another program moved it): they are there.
        assert!(!hooks_gone(Some((960, 540)), (970, 540), true));
        assert!(hooks_gone(Some((960, 540)), (970, 540), false));
    }

    #[test]
    fn a_parked_pointer_that_drifted_is_parked_again() {
        assert_eq!(repark(&ONE, (960, 540), (960, 540)), None);
        assert_eq!(repark(&ONE, (960, 540), (5, 5)), Some((960, 540)));
        // Its screen is gone: the middle of one that is there.
        let left = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }];
        assert_eq!(repark(&left, (960, 540), (960, 540)), Some((-960, 540)));
    }

    #[test]
    fn x_buttons_and_wheel_notches() {
        assert_eq!(x_button(1, true), Some(Local::Button { button: MouseButton::Left, down: true }));
        assert_eq!(x_button(3, false), Some(Local::Button { button: MouseButton::Right, down: false }));
        assert_eq!(x_button(9, true), Some(Local::Button { button: MouseButton::Forward, down: true }));
        assert_eq!(x_button(4, true), Some(Local::Scroll { dx: 0.0, dy: 1.0 }));
        assert_eq!(x_button(5, true), Some(Local::Scroll { dx: 0.0, dy: -1.0 }));
        assert_eq!(x_button(6, true), Some(Local::Scroll { dx: -1.0, dy: 0.0 }));
        assert_eq!(x_button(4, false), None);
        assert_eq!(x_button(12, true), None);
    }

    #[test]
    fn evdev_buttons() {
        assert_eq!(evdev_button(0x110, true), Some(Local::Button { button: MouseButton::Left, down: true }));
        assert_eq!(evdev_button(0x112, false), Some(Local::Button { button: MouseButton::Middle, down: false }));
        assert_eq!(evdev_button(0x113, true), Some(Local::Button { button: MouseButton::Back, down: true }));
        assert_eq!(evdev_button(0x120, true), None);
    }

    #[test]
    fn lock_bits() {
        assert_eq!(x_locks(0x2), (true, false));
        assert_eq!(x_locks(0x10 | 0x1), (false, true));
    }

    #[test]
    fn raw_valuators_x_and_y() {
        assert_eq!(raw_xy(&[0b11], &[(3, 0x8000_0000), (-2, 0)]), (3.5, -2.0));
        assert_eq!(raw_xy(&[0b10], &[(4, 0)]), (0.0, 4.0));
        assert_eq!(raw_xy(&[0b101], &[(1, 0), (9, 0)]), (1.0, 0.0));
    }

    #[test]
    fn fractions_of_a_pixel_add_up() {
        let mut c = Carry::default();
        assert_eq!(c.take(0.4, 0.0), (0, 0));
        assert_eq!(c.take(0.4, 0.0), (0, 0));
        assert_eq!(c.take(0.4, -1.5), (1, -1));
        assert_eq!(c.take(0.0, -0.5), (0, -1));
    }

    #[test]
    fn libei_scrolls() {
        assert_eq!(ei_scroll_discrete(0, 120), Local::Scroll { dx: 0.0, dy: -1.0 });
        assert_eq!(ei_scroll_discrete(-240, 0), Local::Scroll { dx: -2.0, dy: 0.0 });
        assert_eq!(ei_scroll(0.0, -30.0), Local::Scroll { dx: 0.0, dy: 2.0 });
    }

    #[test]
    fn barriers_cover_only_the_open_sides() {
        assert_eq!(
            barriers(&ONE),
            vec![
                (Side::Left, (0, 0, 0, 1079)),
                (Side::Right, (1920, 0, 1920, 1079)),
                (Side::Top, (0, 0, 1919, 0)),
                (Side::Bottom, (0, 1080, 1919, 1080)),
            ]
        );
        // A bigger screen with a smaller one at its right: only the open stretch of the shared side.
        let two = [ScreenRect { x: 0, y: 0, w: 2560, h: 1440 }, ScreenRect { x: 2560, y: 0, w: 1920, h: 1080 }];
        let b = barriers(&two);
        assert!(b.contains(&(Side::Right, (2560, 1080, 2560, 1439))));
        assert!(!b.iter().any(|(s, (x, y0, ..))| *s == Side::Left && *x == 2560 && *y0 == 0));
        assert!(b.contains(&(Side::Right, (4480, 0, 4480, 1079))));
    }

    #[test]
    fn an_activation_is_a_push_at_that_side() {
        let b = barriers(&ONE);
        assert_eq!(edge_at(&b, 2, (1920.4, 500.6)), Some((Side::Right, 1919, 501)));
        assert_eq!(edge_at(&b, 1, (-0.2, 10.0)), Some((Side::Left, 0, 10)));
        assert_eq!(edge_at(&b, 9, (5.0, 5.0)), None);
    }

    #[test]
    fn which_session_is_wayland() {
        assert!(wayland_session(None, Some("wayland"), None));
        assert!(wayland_session(None, Some("x11"), Some("wayland-0")));
        assert!(!wayland_session(None, Some("x11"), None));
        assert!(!wayland_session(Some("0"), Some("wayland"), Some("wayland-0")));
        assert!(wayland_session(Some("1"), Some("x11"), None));
    }

    #[test]
    fn moves_before_the_park_warp_count_from_where_the_pointer_was() {
        // Grabbed at (1900, 500), parked at (960, 540); the warp is request 10.
        let mut p = Parked::new((960, 540), (1900, 500));
        p.warped(10);
        // A move the server made before it handled the warp: from where the pointer was.
        assert_eq!(p.motion(9, (1910, 505)), ((10, 5), false));
        // The warp's own event: nothing moved.
        assert_eq!(p.motion(10, (960, 540)), ((0, 0), false));
        // After it: from the park point, and back there.
        assert_eq!(p.motion(11, (970, 540)), ((10, 0), true));
    }

    #[test]
    fn one_park_warp_at_a_time() {
        let mut p = Parked::new((960, 540), (960, 540));
        assert_eq!(p.motion(3, (965, 540)), ((5, 0), true));
        p.warped(4);
        // Before the server has the warp: moves add up from the last event, no second warp.
        assert_eq!(p.motion(3, (970, 541)), ((5, 1), false));
        assert_eq!(p.motion(4, (960, 540)), ((0, 0), false));
        assert_eq!(p.motion(4, (958, 540)), ((-2, 0), true));
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut p = Parked::new((960, 540), (960, 540));
        p.warped(2);
        // 65535 is before 2 once the counter wrapped.
        assert_eq!(p.motion(65535, (961, 540)), ((1, 0), false));
        assert_eq!(p.motion(3, (962, 540)), ((2, 0), true));
    }
}
