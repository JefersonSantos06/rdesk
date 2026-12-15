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
}
