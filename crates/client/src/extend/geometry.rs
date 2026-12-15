//! Where the pointer lands when it leaves a computer by an edge, by the group's arrangement.
//!
//! Every computer's screens are laid in one plane, shifted by where its owner placed it. The
//! pointer leaving screen `S` by a side goes to the nearest screen of another computer beyond
//! that side whose span overlaps `S`'s, entering on its near edge at the same proportion of
//! the edge: placeholder sizes in the arrangement leave gaps and overlaps once the real sizes
//! are known, and neither stops a crossing.

pub use rdesk_proto::{ScreenRect, Side};

/// A computer, by its host ID.
pub type HostId = [u8; 32];

/// A computer in the arrangement: its screens, in its own coordinates, start at `origin` in
/// the plane.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub host: HostId,
    pub origin: (i32, i32),
    pub screens: Vec<ScreenRect>,
}

/// Where a pointer leaving a computer by an edge goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crossing {
    /// Onto `host`, at (`x`, `y`) in its own coordinates.
    To { host: HostId, x: i32, y: i32 },
    /// Nowhere: it stays.
    Wall,
}

/// A screen in the plane, as spans: `[x0, x1)` × `[y0, y1)`.
#[derive(Debug, Clone, Copy)]
struct Area {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Area {
    fn of(r: &ScreenRect, origin: (i32, i32)) -> Self {
        let (x0, y0) = (i64::from(r.x) + i64::from(origin.0), i64::from(r.y) + i64::from(origin.1));
        Area { x0, y0, x1: x0 + i64::from(r.w.max(1)), y1: y0 + i64::from(r.h.max(1)) }
    }

    /// How far (`x`, `y`) is from this area (0 inside).
    fn distance(&self, x: i64, y: i64) -> i64 {
        let dx = (self.x0 - x).max(x - (self.x1 - 1)).max(0);
        let dy = (self.y0 - y).max(y - (self.y1 - 1)).max(0);
        dx + dy
    }

    /// The span along the edge crossed by `side`, and the span across it.
    fn spans(&self, side: Side) -> ((i64, i64), (i64, i64)) {
        match side {
            Side::Left | Side::Right => ((self.y0, self.y1), (self.x0, self.x1)),
            Side::Top | Side::Bottom => ((self.x0, self.x1), (self.y0, self.y1)),
        }
    }
}

/// Where the pointer goes when it leaves `from` by `side` at `at` (in `from`'s coordinates).
/// A nearest neighbour that is not `reachable` is a wall: the pointer never skips it.
pub fn cross(
    layout: &[Placed],
    from: HostId,
    side: Side,
    at: (i32, i32),
    reachable: &dyn Fn(&HostId) -> bool,
) -> Crossing {
    let Some(me) = layout.iter().find(|p| p.host == from) else { return Crossing::Wall };
    let (px, py) = (i64::from(at.0) + i64::from(me.origin.0), i64::from(at.1) + i64::from(me.origin.1));
    let Some(s) = me.screens.iter().map(|r| Area::of(r, me.origin)).min_by_key(|a| a.distance(px, py)) else {
        return Crossing::Wall;
    };
    let (s_along, s_across) = s.spans(side);
    let p_along = match side {
        Side::Left | Side::Right => py,
        Side::Top | Side::Bottom => px,
    };
    let centre = |(a, b): (i64, i64)| a + b; // twice the centre: compared only
    let beyond = |t: &Area| {
        let t_across = t.spans(side).1;
        match side {
            Side::Right | Side::Bottom => centre(t_across) > centre(s_across),
            Side::Left | Side::Top => centre(t_across) < centre(s_across),
        }
    };
    // How far past `S`'s far edge `t`'s near edge is (negative: they overlap).
    let gap = |t: &Area| {
        let t_across = t.spans(side).1;
        match side {
            Side::Right | Side::Bottom => t_across.0 - s_across.1,
            Side::Left | Side::Top => s_across.0 - t_across.1,
        }
    };
    let overlaps = |t: &Area| {
        let (a, b) = t.spans(side).0;
        a < s_along.1 && s_along.0 < b
    };
    let best = layout
        .iter()
        .filter(|p| p.host != from)
        .flat_map(|p| p.screens.iter().map(move |r| (p, Area::of(r, p.origin))))
        .filter(|(_, t)| beyond(t) && overlaps(t))
        .min_by_key(|(_, t)| {
            let (a, b) = t.spans(side).0;
            let holds = a <= p_along && p_along < b;
            (gap(t), !holds, (centre((a, b)) - 2 * p_along).abs())
        });
    let Some((target, t)) = best else { return Crossing::Wall };
    if !reachable(&target.host) {
        return Crossing::Wall;
    }
    // The same proportion of the edge.
    let (t_along, t_across) = t.spans(side);
    let len = s_along.1 - s_along.0;
    let t_len = t_along.1 - t_along.0;
    let along = (t_along.0 + (p_along - s_along.0).clamp(0, len - 1) * t_len / len).clamp(t_along.0, t_along.1 - 1);
    let across = match side {
        Side::Right | Side::Bottom => t_across.0,
        Side::Left | Side::Top => t_across.1 - 1,
    };
    let (x, y) = match side {
        Side::Left | Side::Right => (across, along),
        Side::Top | Side::Bottom => (along, across),
    };
    let (ox, oy) = (i64::from(target.origin.0), i64::from(target.origin.1));
    let fit = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    Crossing::To { host: target.host, x: fit(x - ox), y: fit(y - oy) }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: HostId = [1; 32];
    const B: HostId = [2; 32];
    const C: HostId = [3; 32];
    const D: HostId = [4; 32];

    fn rect(x: i32, y: i32, w: u32, h: u32) -> ScreenRect {
        ScreenRect { x, y, w, h }
    }

    fn placed(host: HostId, origin: (i32, i32), screens: &[ScreenRect]) -> Placed {
        Placed { host, origin, screens: screens.to_vec() }
    }

    fn all(_: &HostId) -> bool {
        true
    }

    /// A 1920×1080 at (0,0) and B 1280×720 at `b`.
    fn pair(b: (i32, i32)) -> Vec<Placed> {
        vec![placed(A, (0, 0), &[rect(0, 0, 1920, 1080)]), placed(B, b, &[rect(0, 0, 1280, 720)])]
    }

    #[test]
    fn crossing_right_enters_on_the_left_edge() {
        assert_eq!(cross(&pair((1920, 0)), A, Side::Right, (1919, 540), &all), Crossing::To { host: B, x: 0, y: 360 });
    }

    #[test]
    fn crossing_into_a_smaller_screen_keeps_the_proportional_height() {
        let l = pair((1920, 0));
        assert_eq!(cross(&l, B, Side::Left, (0, 360), &all), Crossing::To { host: A, x: 1919, y: 540 });
        assert_eq!(cross(&l, B, Side::Left, (0, 719), &all), Crossing::To { host: A, x: 1919, y: 1078 });
    }

    #[test]
    fn a_gap_between_computers_still_crosses() {
        let to_b = Crossing::To { host: B, x: 0, y: 360 };
        assert_eq!(cross(&pair((2100, 0)), A, Side::Right, (1919, 540), &all), to_b);
        assert_eq!(cross(&pair((1800, 0)), A, Side::Right, (1919, 540), &all), to_b);
    }

    #[test]
    fn the_nearest_neighbour_wins_and_an_unreachable_one_is_a_wall() {
        let mut l = pair((1920, 0));
        l.push(placed(C, (3200, 0), &[rect(0, 0, 1920, 1080)]));
        assert_eq!(cross(&l, A, Side::Right, (1919, 540), &all), Crossing::To { host: B, x: 0, y: 360 });
        assert_eq!(cross(&l, A, Side::Right, (1919, 540), &|h| *h != B), Crossing::Wall);
    }

    #[test]
    fn no_neighbour_is_a_wall() {
        assert_eq!(cross(&pair((1920, 0)), A, Side::Left, (0, 10), &all), Crossing::Wall);
    }

    #[test]
    fn crossing_up_and_between_remotes() {
        let mut l = pair((1920, 0));
        l.push(placed(C, (3200, 0), &[rect(0, 0, 1920, 1080)]));
        l.push(placed(D, (0, -1080), &[rect(0, 0, 1920, 1080)]));
        assert_eq!(cross(&l, A, Side::Top, (960, 0), &all), Crossing::To { host: D, x: 960, y: 1079 });
        assert_eq!(cross(&l, B, Side::Right, (1279, 100), &all), Crossing::To { host: C, x: 0, y: 150 });
    }

    #[test]
    fn a_computer_with_two_screens_uses_the_one_held() {
        let l = vec![
            placed(A, (0, 0), &[rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)]),
            placed(B, (3840, 0), &[rect(0, 0, 1280, 720)]),
        ];
        assert_eq!(cross(&l, A, Side::Right, (3839, 540), &all), Crossing::To { host: B, x: 0, y: 360 });
    }
}
