//! The group's coordinator: it takes this computer's physical input and what the other
//! computers say, and answers with what to do. No input or network here: the driver runs it.

use std::collections::{HashMap, HashSet};

use rdesk_common::{t, tf};
use rdesk_proto::{GroupMsg, GroupPlace, GroupPlan, InputEvent, Key, MouseButton};

use super::geometry::{Crossing, HostId, Placed, ScreenRect, Side, cross};

/// This computer's physical input, as the capture sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Local {
    /// The pointer moved by this much.
    Motion {
        dx: i32,
        dy: i32,
    },
    /// The pointer, at home, pushed past the outer edge of this computer's screens at
    /// (`x`, `y`).
    Edge {
        side: Side,
        x: i32,
        y: i32,
    },
    Key {
        key: Key,
        down: bool,
    },
    Button {
        button: MouseButton,
        down: bool,
    },
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// The system stopped showing this computer's input (a password field, the lock screen,
    /// the capture turned off by the system).
    Lost,
    /// The capture can never send input again: the desktop refused it after it started (the
    /// Wayland portal's dialog). This computer only receives from now on.
    Unavailable,
}

/// What the capture does with the input it saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// This computer gets it as usual.
    Pass,
    /// This computer never sees it.
    Swallow,
}

/// What to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// Input for that computer.
    Send(HostId, InputEvent),
    /// The pointer goes onto that computer, at this point of its screens.
    Enter(HostId, i32, i32),
    /// Keep this computer's input from it (`true`) or give it back.
    Grab(bool),
    /// Put this computer's pointer here.
    Warp(i32, i32),
    /// Mail for every other computer in the group.
    Announce(GroupMsg),
    /// Mail for one of them.
    AnnounceTo(HostId, GroupMsg),
    /// Tell the person here.
    Notice(String),
    /// The group is over here.
    Ended,
}

/// Where the pointer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Where {
    Home,
    At(HostId),
}

/// A key or button down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Held {
    Key(Key),
    Button(MouseButton),
}

/// Now, in wall-clock nanoseconds (as plan ids are made).
fn now_nanos() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64)
}

/// A placeholder for a computer whose screens are not known yet: it still stands where it
/// was placed, as a wall.
const UNKNOWN: ScreenRect = ScreenRect { x: 0, y: 0, w: 1920, h: 1080 };

pub struct Coordinator {
    me: HostId,
    plan: GroupPlan,
    screens: HashMap<HostId, Vec<ScreenRect>>,
    /// Computers whose link is down now.
    down: HashSet<HostId>,
    /// Computers that refused the group, and why.
    out: HashMap<HostId, String>,
    at: Where,
    /// Where the pointer left this computer.
    left: (i32, i32),
    leading: bool,
    ended: bool,
    /// Pressed while away and sent there: their release goes there too.
    sent: Vec<Held>,
    /// Sent away, then released there by `ReleaseAll`: their release here is swallowed.
    orphans: Vec<Held>,
    /// Pressed here and not let go yet: their repeats and release stay here.
    home_held: Vec<Held>,
    ctrl: [bool; 2],
    alt: [bool; 2],
    /// The computer that plays the group's sound, if any.
    listener: Option<HostId>,
    /// When that was chosen (wall-clock nanoseconds; 0: not known here yet).
    listener_seq: u64,
}

impl Coordinator {
    pub fn new(me: HostId, plan: GroupPlan, my_screens: Vec<ScreenRect>) -> Self {
        Coordinator {
            me,
            plan,
            screens: HashMap::from([(me, my_screens)]),
            down: HashSet::new(),
            out: HashMap::new(),
            at: Where::Home,
            left: (0, 0),
            leading: false,
            ended: false,
            sent: Vec::new(),
            orphans: Vec::new(),
            home_held: Vec::new(),
            ctrl: [false; 2],
            alt: [false; 2],
            listener: None,
            listener_seq: 0,
        }
    }

    pub fn where_(&self) -> Where {
        self.at
    }

    pub fn plan(&self) -> &GroupPlan {
        &self.plan
    }

    /// A computer's screens, as it said.
    pub fn screens(&mut self, host: HostId, rects: Vec<ScreenRect>) {
        if host != self.me {
            self.screens.insert(host, rects);
        }
    }

    /// This computer's screens changed (a monitor plugged in or out).
    pub fn my_screens(&mut self, rects: Vec<ScreenRect>) {
        if !rects.is_empty() {
            self.screens.insert(self.me, rects);
        }
    }

    /// This computer's physical input.
    pub fn local(&mut self, ev: Local) -> (Verdict, Vec<Out>) {
        if self.ended {
            return (Verdict::Pass, vec![]);
        }
        // Not a touch: the pointer only comes home if it was away.
        if ev == Local::Lost {
            let Where::At(h) = self.at else { return (Verdict::Pass, vec![]) };
            let mut outs = self.come_back(h);
            outs.push(Out::Notice(
                t!(
                    "The pointer came back here: this computer stopped showing its keyboard to rdesk (a password field or the lock screen).",
                    "O cursor voltou para cá: este computador deixou de mostrar o teclado ao rdesk (um campo de senha ou a tela de bloqueio)."
                )
                .into(),
            ));
            return (Verdict::Pass, outs);
        }
        // Not a touch either: this computer only receives from now on.
        if ev == Local::Unavailable {
            let mut outs = match self.at {
                Where::At(h) => self.come_back(h),
                Where::Home => vec![],
            };
            outs.push(Out::Notice(
                t!(
                    "This computer only receives in the keyboard-and-mouse group: its desktop did not let rdesk take the keyboard and mouse.",
                    "Este computador só recebe no grupo de teclado e mouse: a área de trabalho não deixou o rdesk usar o teclado e o mouse."
                )
                .into(),
            ));
            return (Verdict::Pass, outs);
        }
        self.modifiers(ev);
        // Whoever is touched leads.
        let mut outs = Vec::new();
        if !self.leading {
            self.leading = true;
            outs.push(Out::Announce(GroupMsg::Lead { id: self.plan.id, by: self.me }));
        }
        let (verdict, more) = match self.at {
            Where::Home => self.at_home(ev),
            Where::At(h) => self.away(h, ev),
        };
        outs.extend(more);
        (verdict, outs)
    }

    /// Whether this computer is the one being used.
    pub fn leading(&self) -> bool {
        self.leading
    }

    /// The link to `host` came up or went down.
    pub fn link(&mut self, host: HostId, up: bool) -> Vec<Out> {
        if self.ended || host == self.me || self.out.contains_key(&host) {
            return vec![];
        }
        let name = self.name(host);
        if up {
            let mut outs = vec![Out::AnnounceTo(host, GroupMsg::Start(self.plan.clone()))];
            // Who listens, once known here ("nobody" too: a member that missed it while its
            // link was down must hear it). Not known yet: nothing, or it would undo the choice.
            outs.extend(self.listen_msg().map(|msg| Out::AnnounceTo(host, msg)));
            if self.down.remove(&host) {
                outs.push(Out::Notice(tf!(
                    "{name} is back in the keyboard-and-mouse group.",
                    "{name} voltou ao grupo de teclado e mouse."
                )));
            }
            return outs;
        }
        if !self.down.insert(host) {
            return vec![];
        }
        // Its screens come again with the next session.
        self.screens.remove(&host);
        if self.at != Where::At(host) {
            return vec![];
        }
        // No `ReleaseAll`: the host lets go of a session's keys when it ends.
        let mut outs = self.home_at(None, self.left);
        outs.push(Out::Notice(tf!(
            "Lost the connection to {name}: the pointer is back here.",
            "A conexão com {name} caiu: o ponteiro voltou para cá."
        )));
        outs
    }

    /// `host` will not be in the group (refused, too old, an AI agent there…): a wall until a
    /// new plan.
    pub fn refused(&mut self, host: HostId, why: String) -> Vec<Out> {
        if self.ended || host == self.me {
            return vec![];
        }
        self.out.insert(host, why.clone());
        let mut outs = if self.at == Where::At(host) { self.home_at(None, self.left) } else { vec![] };
        let name = self.name(host);
        outs.push(Out::Notice(tf!(
            "{name} left the keyboard-and-mouse group: {why}",
            "{name} saiu do grupo de teclado e mouse: {why}"
        )));
        outs
    }

    /// Mail from another computer of the group.
    pub fn mail(&mut self, msg: GroupMsg) -> Vec<Out> {
        if self.ended {
            return vec![];
        }
        match msg {
            GroupMsg::Start(plan) if plan.id == self.plan.id => self.take_plan(plan),
            GroupMsg::Lead { id, by } if id == self.plan.id && by != self.me && self.is_member(&by) => {
                self.leading = false;
                self.home()
            }
            GroupMsg::Stop { id } if id == self.plan.id => self.end(None),
            // Only a choice newer than the one known here: a computer coming back with an old
            // one does not undo it.
            GroupMsg::Listen { id, at, seq }
                if id == self.plan.id && seq > self.listener_seq && at.is_none_or(|h| self.is_member(&h)) =>
            {
                self.listener = at;
                self.listener_seq = seq;
                vec![]
            }
            _ => vec![],
        }
    }

    /// The computer that plays the group's sound.
    pub fn listener(&self) -> Option<HostId> {
        self.listener
    }

    /// When who listens was chosen (0: not known here yet).
    pub fn listener_seq(&self) -> u64 {
        self.listener_seq
    }

    /// Who listens, to tell another computer; `None` while it is not known here.
    pub fn listen_msg(&self) -> Option<GroupMsg> {
        (self.listener_seq > 0).then_some(GroupMsg::Listen {
            id: self.plan.id,
            at: self.listener,
            seq: self.listener_seq,
        })
    }

    /// Chosen here: `at` plays the group's sound (`None`: nobody). Everyone hears of it.
    pub fn listen(&mut self, at: Option<HostId>) -> Vec<Out> {
        if self.ended || at.is_some_and(|h| !self.is_member(&h)) {
            return vec![];
        }
        self.listener = at;
        // Newer than any choice known here, even with a clock that went back.
        self.listener_seq = now_nanos().max(self.listener_seq.saturating_add(1));
        vec![Out::Announce(GroupMsg::Listen { id: self.plan.id, at, seq: self.listener_seq })]
    }

    /// Parar here: the group ends everywhere.
    pub fn stop(&mut self) -> Vec<Out> {
        if self.ended {
            return vec![];
        }
        self.end(Some(GroupMsg::Stop { id: self.plan.id }))
    }

    /// The app is closing: the group ends here, the others carry on.
    pub fn quit(&mut self) -> Vec<Out> {
        if self.ended {
            return vec![];
        }
        self.end(None)
    }

    fn end(&mut self, tell: Option<GroupMsg>) -> Vec<Out> {
        let mut outs = self.home();
        outs.extend(tell.map(Out::Announce));
        outs.push(Out::Ended);
        self.ended = true;
        outs
    }

    /// The pointer comes home to where it left, if it is away.
    fn home(&mut self) -> Vec<Out> {
        match self.at {
            Where::At(h) => self.come_back(h),
            Where::Home => vec![],
        }
    }

    /// `host` says its pointer pushed past its edge.
    pub fn edge_push(&mut self, host: HostId, side: Side, x: i32, y: i32) -> Vec<Out> {
        if self.ended || self.at != Where::At(host) {
            return vec![];
        }
        match self.cross(host, side, (x, y)) {
            Crossing::To { host: to, x, y } if to == self.me => self.home_at(Some(host), (x, y)),
            Crossing::To { host: to, x, y } => {
                self.drop_held();
                self.at = Where::At(to);
                vec![Out::Send(host, InputEvent::ReleaseAll), Out::Enter(to, x, y)]
            }
            Crossing::Wall => vec![],
        }
    }

    /// The arrangement changed here: everyone hears of it.
    pub fn replan(&mut self, plan: GroupPlan) -> Vec<Out> {
        let mut outs = self.take_plan(plan.clone());
        outs.push(Out::Announce(GroupMsg::Start(plan)));
        outs
    }

    /// A new plan for the same group; the pointer comes home if its computer left it, and
    /// the group ends here if this computer left it.
    fn take_plan(&mut self, plan: GroupPlan) -> Vec<Out> {
        self.plan = plan;
        // Refusals were for the old plan: a new one tries them again.
        self.out.clear();
        if self.listener.is_some_and(|h| !self.is_member(&h)) {
            self.listener = None;
        }
        if !self.is_member(&self.me) {
            return self.end(None);
        }
        match self.at {
            Where::At(h) if !self.plan.members.iter().any(|m| m.host == h) => self.come_back(h),
            _ => vec![],
        }
    }

    fn at_home(&mut self, ev: Local) -> (Verdict, Vec<Out>) {
        let held = match ev {
            Local::Key { key, down } => Some((Held::Key(key), down)),
            Local::Button { button, down } => Some((Held::Button(button), down)),
            _ => None,
        };
        if let Some((held, down)) = held {
            // Let go of away (`ReleaseAll`), and released now: this computer never had it.
            if !down && take(&mut self.orphans, held) {
                return (Verdict::Swallow, vec![]);
            }
            if down {
                // Still held from away, now repeating here: from now on it is this computer's.
                take(&mut self.orphans, held);
                add(&mut self.home_held, held);
            } else {
                take(&mut self.home_held, held);
            }
            return (Verdict::Pass, vec![]);
        }
        let Local::Edge { side, x, y } = ev else { return (Verdict::Pass, vec![]) };
        match self.cross(self.me, side, (x, y)) {
            Crossing::To { host, x: ex, y: ey } if host != self.me => {
                self.left = (x, y);
                self.at = Where::At(host);
                (Verdict::Swallow, vec![Out::Grab(true), Out::Enter(host, ex, ey)])
            }
            _ => (Verdict::Pass, vec![]),
        }
    }

    fn away(&mut self, h: HostId, ev: Local) -> (Verdict, Vec<Out>) {
        let outs = match ev {
            Local::Motion { dx, dy } => moves(dx, dy).into_iter().map(|e| Out::Send(h, e)).collect(),
            Local::Edge { .. } | Local::Lost | Local::Unavailable => vec![],
            Local::Scroll { dx, dy } => vec![Out::Send(h, InputEvent::Scroll { dx, dy })],
            Local::Key { key: Key::Escape, down: true } if self.ctrl.contains(&true) && self.alt.contains(&true) => {
                add(&mut self.orphans, Held::Key(Key::Escape));
                return (Verdict::Swallow, self.come_back(h));
            }
            Local::Key { key, down } => return self.held(h, Held::Key(key), down, InputEvent::Key { key, down }),
            Local::Button { button, down } => {
                return self.held(h, Held::Button(button), down, InputEvent::MouseButton { button, down });
            }
        };
        (Verdict::Swallow, outs)
    }

    /// A key or button away: its release goes where it was pressed. A key the system
    /// repeats goes where it was first pressed, or nowhere if that computer let go of it.
    fn held(&mut self, h: HostId, held: Held, down: bool, ev: InputEvent) -> (Verdict, Vec<Out>) {
        if down {
            if self.home_held.contains(&held) || self.orphans.contains(&held) {
                return (Verdict::Swallow, vec![]);
            }
            add(&mut self.sent, held);
            return (Verdict::Swallow, vec![Out::Send(h, ev)]);
        }
        if take(&mut self.sent, held) {
            return (Verdict::Swallow, vec![Out::Send(h, ev)]);
        }
        if take(&mut self.orphans, held) {
            return (Verdict::Swallow, vec![]);
        }
        // Pressed here before the pointer left (or before the group): let go here.
        take(&mut self.home_held, held);
        (Verdict::Pass, vec![])
    }

    fn modifiers(&mut self, ev: Local) {
        if let Local::Key { key, down } = ev {
            match key {
                Key::ControlLeft => self.ctrl[0] = down,
                Key::ControlRight => self.ctrl[1] = down,
                Key::AltLeft => self.alt[0] = down,
                Key::AltRight => self.alt[1] = down,
                _ => {}
            }
        }
    }

    /// The pointer comes home from `h` to where it left, letting go of everything there.
    fn come_back(&mut self, h: HostId) -> Vec<Out> {
        self.home_at(Some(h), self.left)
    }

    /// The pointer comes home at `at`; `release`: the computer it was on, told to let go of
    /// everything (`None` when that link is gone).
    fn home_at(&mut self, release: Option<HostId>, at: (i32, i32)) -> Vec<Out> {
        self.drop_held();
        self.at = Where::Home;
        let mut outs = Vec::new();
        if let Some(h) = release {
            outs.push(Out::Send(h, InputEvent::ReleaseAll));
        }
        outs.extend([Out::Warp(at.0, at.1), Out::Grab(false)]);
        outs
    }

    /// Everything pressed away was let go there: its release here is swallowed.
    fn drop_held(&mut self) {
        for held in std::mem::take(&mut self.sent) {
            add(&mut self.orphans, held);
        }
    }

    fn is_member(&self, h: &HostId) -> bool {
        self.plan.members.iter().any(|m| m.host == *h)
    }

    fn reachable(&self, h: &HostId) -> bool {
        *h == self.me
            || (self.is_member(h)
                && !self.down.contains(h)
                && !self.out.contains_key(h)
                && self.screens.contains_key(h))
    }

    /// Where the pointer goes, by the boxes as arranged: each computer's real screens are
    /// fitted into its box, and the point it lands on is taken back to its real screens.
    /// The sides of this computer with another computer of the arrangement beyond them,
    /// whether or not it can be reached now: where a capture that has to fence the edges in
    /// advance (Wayland's barriers) puts them.
    pub fn open_sides(&self) -> Vec<Side> {
        let mine = self.screens.get(&self.me).cloned().unwrap_or_default();
        [Side::Left, Side::Right, Side::Top, Side::Bottom]
            .into_iter()
            .filter(|&side| {
                mine.iter().any(|r| {
                    let (x1, y1) = (r.x + r.w as i32 - 1, r.y + r.h as i32 - 1);
                    let points = match side {
                        Side::Left => [(r.x, r.y), (r.x, (r.y + y1) / 2), (r.x, y1)],
                        Side::Right => [(x1, r.y), (x1, (r.y + y1) / 2), (x1, y1)],
                        Side::Top => [(r.x, r.y), ((r.x + x1) / 2, r.y), (x1, r.y)],
                        Side::Bottom => [(r.x, y1), ((r.x + x1) / 2, y1), (x1, y1)],
                    };
                    points.into_iter().any(|at| {
                        matches!(self.cross_with(self.me, side, at, &|h| self.is_member(h)), Crossing::To { host, .. } if host != self.me)
                    })
                })
            })
            .collect()
    }

    fn cross(&self, from: HostId, side: Side, at: (i32, i32)) -> Crossing {
        self.cross_with(from, side, at, &|h| self.reachable(h))
    }

    fn cross_with(&self, from: HostId, side: Side, at: (i32, i32), reachable: &dyn Fn(&HostId) -> bool) -> Crossing {
        let shapes: Vec<(HostId, Shape)> = self.plan.members.iter().map(|m| (m.host, self.shape(m))).collect();
        let shape = |h: &HostId| shapes.iter().find(|(s, _)| s == h).map(|(_, s)| s);
        let Some(start) = shape(&from) else { return Crossing::Wall };
        let layout: Vec<Placed> = self
            .plan
            .members
            .iter()
            .zip(&shapes)
            .map(|(m, (_, s))| Placed { host: m.host, origin: (m.x, m.y), screens: s.boxed.clone() })
            .collect();
        match cross(&layout, from, side, start.to_box(at), reachable) {
            Crossing::To { host, x, y } => match shape(&host) {
                Some(s) => {
                    let (x, y) = s.to_real((x, y));
                    Crossing::To { host, x, y }
                }
                None => Crossing::Wall,
            },
            Crossing::Wall => Crossing::Wall,
        }
    }

    /// A computer's real screens and the same fitted into its box.
    fn shape(&self, m: &GroupPlace) -> Shape {
        let real = self.screens.get(&m.host).cloned().unwrap_or_else(|| vec![UNKNOWN]);
        Shape::new(real, (m.w, m.h))
    }

    fn name(&self, h: HostId) -> String {
        self.plan.members.iter().find(|m| m.host == h).map(|m| m.name.clone()).unwrap_or_default()
    }
}

/// Adds `held` once.
fn add(list: &mut Vec<Held>, held: Held) {
    if !list.contains(&held) {
        list.push(held);
    }
}

/// Removes `held`; whether it was there.
fn take(list: &mut Vec<Held>, held: Held) -> bool {
    let before = list.len();
    list.retain(|h| *h != held);
    list.len() != before
}

/// A computer's real screens, and the same fitted into the box it was given in the
/// arrangement (box coordinates start at 0, 0).
struct Shape {
    real: Vec<ScreenRect>,
    boxed: Vec<ScreenRect>,
}

impl Shape {
    fn new(real: Vec<ScreenRect>, size: (u32, u32)) -> Self {
        let x0 = real.iter().map(|r| i64::from(r.x)).min().unwrap_or(0);
        let y0 = real.iter().map(|r| i64::from(r.y)).min().unwrap_or(0);
        let x1 = real.iter().map(|r| i64::from(r.x) + i64::from(r.w)).max().unwrap_or(1);
        let y1 = real.iter().map(|r| i64::from(r.y) + i64::from(r.h)).max().unwrap_or(1);
        let (bw, bh) = ((x1 - x0).max(1), (y1 - y0).max(1));
        // A box of no size (an old plan): the screens' own bounds.
        let (w, h) = if size.0 == 0 || size.1 == 0 { (bw, bh) } else { (i64::from(size.0), i64::from(size.1)) };
        let boxed = real
            .iter()
            .map(|r| {
                let (rx, ry) = (i64::from(r.x) - x0, i64::from(r.y) - y0);
                let (sx, sy) = (rx * w / bw, ry * h / bh);
                let ex = (rx + i64::from(r.w)) * w / bw;
                let ey = (ry + i64::from(r.h)) * h / bh;
                ScreenRect { x: sx as i32, y: sy as i32, w: (ex - sx).max(1) as u32, h: (ey - sy).max(1) as u32 }
            })
            .collect();
        Shape { real, boxed }
    }

    /// A point of the real screens, in the box.
    fn to_box(&self, p: (i32, i32)) -> (i32, i32) {
        map(&self.real, &self.boxed, p)
    }

    /// A point of the box, on the real screens.
    fn to_real(&self, p: (i32, i32)) -> (i32, i32) {
        map(&self.boxed, &self.real, p)
    }
}

/// `p` from the screen of `from` that holds it (or the nearest) to the same place on the
/// matching screen of `to`; edges map onto edges.
fn map(from: &[ScreenRect], to: &[ScreenRect], p: (i32, i32)) -> (i32, i32) {
    let distance = |r: &ScreenRect| {
        let dx = (r.x - p.0).max(p.0 - (r.x + r.w as i32 - 1)).max(0);
        let dy = (r.y - p.1).max(p.1 - (r.y + r.h as i32 - 1)).max(0);
        i64::from(dx) + i64::from(dy)
    };
    let Some(i) = (0..from.len().min(to.len())).min_by_key(|i| distance(&from[*i])) else { return p };
    let (f, t) = (&from[i], &to[i]);
    (axis(p.0, f.x, f.w, t.x, t.w), axis(p.1, f.y, f.h, t.y, t.h))
}

/// One axis of [`map`].
fn axis(v: i32, from: i32, from_len: u32, to: i32, to_len: u32) -> i32 {
    let (fl, tl) = (i64::from(from_len.max(1)), i64::from(to_len.max(1)));
    let off = (i64::from(v) - i64::from(from)).clamp(0, fl - 1);
    let out = if off == fl - 1 { tl - 1 } else { (off * tl / fl).min(tl - 1) };
    (i64::from(to) + out) as i32
}

/// A pointer move as relative moves that fit the protocol.
fn moves(mut dx: i32, mut dy: i32) -> Vec<InputEvent> {
    let mut out = Vec::new();
    loop {
        let (sx, sy) = (dx.clamp(-32767, 32767), dy.clamp(-32767, 32767));
        out.push(InputEvent::MouseMoveBy { dx: sx as i16, dy: sy as i16 });
        (dx, dy) = (dx - sx, dy - sy);
        if dx == 0 && dy == 0 {
            return out;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Out::*;

    pub(super) const A: HostId = [1; 32];
    pub(super) const B: HostId = [2; 32];

    pub(super) fn plan() -> GroupPlan {
        GroupPlan {
            id: 5,
            owner: Some(3),
            members: vec![
                GroupPlace { host: A, name: "Mac".into(), x: 0, y: 0, w: 1920, h: 1080 },
                GroupPlace { host: B, name: "Casa".into(), x: 1920, y: 0, w: 1280, h: 720 },
            ],
        }
    }

    /// A (this computer, 1920×1080) and B (1280×720) at its right, B's screens known, this
    /// computer already leading.
    pub(super) fn coordinator() -> Coordinator {
        let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        c.local(Local::Motion { dx: 0, dy: 0 });
        c
    }

    pub(super) fn key(key: Key, down: bool) -> Local {
        Local::Key { key, down }
    }

    fn send_key(key: Key, down: bool) -> Out {
        Send(B, InputEvent::Key { key, down })
    }

    /// Crossed onto B at (0, 360), from (1919, 540).
    pub(super) fn away() -> Coordinator {
        let mut c = coordinator();
        c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 });
        assert_eq!(c.where_(), Where::At(B));
        c
    }

    #[test]
    fn crossing_away_grabs_and_enters() {
        let mut c = coordinator();
        assert_eq!(
            c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }),
            (Verdict::Swallow, vec![Grab(true), Enter(B, 0, 360)])
        );
        assert_eq!(
            c.local(Local::Motion { dx: 40000, dy: -3 }),
            (
                Verdict::Swallow,
                vec![
                    Send(B, InputEvent::MouseMoveBy { dx: 32767, dy: -3 }),
                    Send(B, InputEvent::MouseMoveBy { dx: 7233, dy: 0 })
                ]
            )
        );
        assert_eq!(
            c.local(Local::Scroll { dx: 0.0, dy: -1.0 }),
            (Verdict::Swallow, vec![Send(B, InputEvent::Scroll { dx: 0.0, dy: -1.0 })])
        );
    }

    #[test]
    fn a_key_held_before_crossing_is_let_go_at_home() {
        let mut c = coordinator();
        assert_eq!(c.local(key(Key::ShiftLeft, true)), (Verdict::Pass, vec![]));
        assert_eq!(c.local(Local::Button { button: MouseButton::Left, down: true }), (Verdict::Pass, vec![]));
        c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 });
        assert_eq!(c.local(key(Key::KeyA, true)), (Verdict::Swallow, vec![send_key(Key::KeyA, true)]));
        assert_eq!(c.local(key(Key::KeyA, false)), (Verdict::Swallow, vec![send_key(Key::KeyA, false)]));
        assert_eq!(c.local(key(Key::ShiftLeft, false)), (Verdict::Pass, vec![]));
        assert_eq!(c.local(Local::Button { button: MouseButton::Left, down: false }), (Verdict::Pass, vec![]));
    }

    #[test]
    fn an_edge_push_brings_it_home_at_the_proportional_height() {
        let mut c = away();
        assert_eq!(
            c.edge_push(B, Side::Left, 0, 100),
            vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 150), Grab(false)]
        );
        assert_eq!(c.where_(), Where::Home);
    }

    #[test]
    fn ctrl_alt_esc_comes_home_where_it_left() {
        let mut c = away();
        assert_eq!(c.local(key(Key::ControlLeft, true)), (Verdict::Swallow, vec![send_key(Key::ControlLeft, true)]));
        assert_eq!(c.local(key(Key::AltLeft, true)), (Verdict::Swallow, vec![send_key(Key::AltLeft, true)]));
        assert_eq!(
            c.local(key(Key::Escape, true)),
            (Verdict::Swallow, vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)])
        );
        assert_eq!(c.where_(), Where::Home);
        assert_eq!(c.local(key(Key::Escape, false)), (Verdict::Swallow, vec![]));
        assert_eq!(c.local(key(Key::ControlLeft, false)), (Verdict::Swallow, vec![]));
        assert_eq!(c.local(key(Key::AltLeft, false)), (Verdict::Swallow, vec![]));
        // At home it is an ordinary key press.
        for k in [Key::ControlLeft, Key::AltLeft, Key::Escape] {
            assert_eq!(c.local(key(k, true)), (Verdict::Pass, vec![]));
        }
    }

    #[test]
    fn a_push_into_a_wall_stays() {
        let mut c = away();
        assert_eq!(c.edge_push(B, Side::Right, 1279, 10), vec![]);
        assert_eq!(c.where_(), Where::At(B));
        // A push from a computer the pointer is not at is ignored.
        assert_eq!(c.edge_push(A, Side::Left, 0, 10), vec![]);
    }

    #[test]
    fn an_edge_into_nobody_passes() {
        let mut c = coordinator();
        assert_eq!(c.local(Local::Edge { side: Side::Left, x: 0, y: 10 }), (Verdict::Pass, vec![]));
        assert_eq!(c.where_(), Where::Home);
    }

    #[test]
    fn a_new_plan_without_the_computer_brings_the_pointer_home() {
        let mut c = away();
        let mut p = plan();
        p.members.retain(|m| m.host != B);
        let outs = c.replan(p.clone());
        assert_eq!(
            outs,
            vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false), Announce(GroupMsg::Start(p))]
        );
        assert_eq!(c.where_(), Where::Home);
    }

    #[test]
    fn touching_here_makes_this_computer_lead() {
        let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        assert!(!c.leading());
        assert_eq!(
            c.local(Local::Motion { dx: 3, dy: 0 }),
            (Verdict::Pass, vec![Announce(GroupMsg::Lead { id: 5, by: A })])
        );
        assert!(c.leading());
        assert_eq!(c.local(Local::Motion { dx: 3, dy: 0 }), (Verdict::Pass, vec![]));
    }

    #[test]
    fn someone_else_leading_brings_the_pointer_home() {
        let mut c = away();
        assert_eq!(
            c.mail(GroupMsg::Lead { id: 5, by: B }),
            vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)]
        );
        assert_eq!(c.where_(), Where::Home);
        assert!(!c.leading());
        // Touched again: it leads again.
        assert_eq!(c.local(Local::Motion { dx: 1, dy: 0 }).1, vec![Announce(GroupMsg::Lead { id: 5, by: A })]);
    }

    #[test]
    fn a_drop_brings_the_pointer_home_and_walls_that_computer() {
        let mut c = away();
        let outs = c.link(B, false);
        assert_eq!(&outs[..2], &[Warp(1919, 540), Grab(false)]);
        assert!(matches!(&outs[2], Notice(n) if n.contains("Casa")), "{outs:?}");
        assert_eq!(outs.len(), 3);
        assert_eq!(c.where_(), Where::Home);
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
    }

    #[test]
    fn a_computer_back_gets_the_group_again() {
        let mut c = coordinator();
        assert_eq!(c.link(B, true), vec![AnnounceTo(B, GroupMsg::Start(plan()))]);
        c.link(B, false);
        let outs = c.link(B, true);
        assert_eq!(outs[0], AnnounceTo(B, GroupMsg::Start(plan())));
        assert!(matches!(&outs[1], Notice(n) if n.contains("Casa")), "{outs:?}");
        // A wall until its screens come again.
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }).1, vec![Grab(true), Enter(B, 0, 360)]);
    }

    #[test]
    fn a_refusal_is_a_wall_with_a_notice() {
        let mut c = away();
        let outs = c.refused(B, "too old".into());
        assert_eq!(&outs[..2], &[Warp(1919, 540), Grab(false)]);
        assert!(matches!(&outs[2], Notice(n) if n.contains("Casa") && n.contains("too old")), "{outs:?}");
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
        // Its link coming up does not let it back.
        c.link(B, true);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
    }

    #[test]
    fn stop_here_tells_everyone_and_ends() {
        let mut c = away();
        assert_eq!(
            c.stop(),
            vec![
                Send(B, InputEvent::ReleaseAll),
                Warp(1919, 540),
                Grab(false),
                Announce(GroupMsg::Stop { id: 5 }),
                Ended
            ]
        );
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
        assert_eq!(c.stop(), vec![]);
    }

    #[test]
    fn stop_from_elsewhere_ends_without_telling() {
        let mut c = coordinator();
        assert_eq!(c.mail(GroupMsg::Stop { id: 5 }), vec![Ended]);
    }

    #[test]
    fn quitting_here_ends_only_here() {
        let mut c = away();
        assert_eq!(c.quit(), vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false), Ended]);
    }

    #[test]
    fn mail_for_another_group_is_ignored() {
        let mut c = away();
        assert_eq!(c.mail(GroupMsg::Stop { id: 6 }), vec![]);
        assert_eq!(c.mail(GroupMsg::Lead { id: 6, by: B }), vec![]);
        assert_eq!(c.where_(), Where::At(B));
        // A new arrangement of this group is taken without announcing it again.
        let mut p = plan();
        p.members[1].y = 100;
        assert_eq!(c.mail(GroupMsg::Start(p.clone())), vec![]);
        assert_eq!(c.plan(), &p);
    }

    fn listen(at: Option<HostId>, seq: u64) -> GroupMsg {
        GroupMsg::Listen { id: 5, at, seq }
    }

    #[test]
    fn choosing_who_listens_tells_everyone() {
        let mut c = coordinator();
        let outs = c.listen(Some(B));
        assert_eq!(outs, vec![Announce(listen(Some(B), c.listener_seq()))]);
        assert!(c.listener_seq() > 0);
        assert_eq!(c.listener(), Some(B));
        // Not a member: ignored.
        assert_eq!(c.listen(Some([9; 32])), vec![]);
        assert_eq!(c.listener(), Some(B));
        let before = c.listener_seq();
        assert_eq!(c.listen(None), vec![Announce(listen(None, c.listener_seq()))]);
        assert_eq!(c.listener(), None);
        assert!(c.listener_seq() > before, "each choice is newer than the last");
    }

    #[test]
    fn a_choice_here_is_newer_than_any_known_even_from_a_clock_ahead() {
        let mut c = coordinator();
        c.mail(listen(Some(A), u64::MAX - 1));
        c.listen(Some(B));
        assert_eq!(c.listener_seq(), u64::MAX);
        assert_eq!(c.listener(), Some(B));
    }

    #[test]
    fn mail_says_who_listens() {
        let mut c = coordinator();
        assert_eq!(c.mail(listen(Some(A), 10)), vec![]);
        assert_eq!(c.listener(), Some(A));
        assert_eq!(c.listener_seq(), 10);
        // Another group's.
        c.mail(GroupMsg::Listen { id: 6, at: None, seq: 20 });
        assert_eq!(c.listener(), Some(A));
        // Someone outside the group cannot be the listener.
        c.mail(listen(Some([9; 32]), 30));
        assert_eq!(c.listener(), Some(A));
        assert_eq!(c.listener_seq(), 10);
    }

    #[test]
    fn a_newer_choice_from_mail_is_applied() {
        let mut c = coordinator();
        c.mail(listen(Some(A), 10));
        c.mail(listen(None, 11));
        assert_eq!((c.listener(), c.listener_seq()), (None, 11));
        c.mail(listen(Some(B), 12));
        assert_eq!((c.listener(), c.listener_seq()), (Some(B), 12));
    }

    #[test]
    fn an_equal_or_older_choice_is_ignored() {
        let mut c = coordinator();
        c.mail(listen(Some(A), 10));
        c.mail(listen(Some(B), 10));
        assert_eq!((c.listener(), c.listener_seq()), (Some(A), 10));
        c.mail(listen(None, 9));
        assert_eq!((c.listener(), c.listener_seq()), (Some(A), 10));
    }

    #[test]
    fn an_old_value_coming_back_does_not_undo_a_newer_choice() {
        let mut c = coordinator();
        c.mail(listen(Some(B), 10));
        // B drops; the listener is changed here meanwhile.
        c.link(B, false);
        c.listen(Some(A));
        let chosen = c.listener_seq();
        // B comes back and says what it knew.
        let outs = c.link(B, true);
        assert!(outs.contains(&AnnounceTo(B, listen(Some(A), chosen))), "{outs:?}");
        assert_eq!(c.mail(listen(Some(B), 10)), vec![]);
        assert_eq!((c.listener(), c.listener_seq()), (Some(A), chosen));
        // Nor does a "nobody" from before.
        c.mail(listen(None, chosen - 1));
        assert_eq!(c.listener(), Some(A));
    }

    #[test]
    fn a_member_that_does_not_know_yet_announces_nothing() {
        let mut c = coordinator();
        assert_eq!(c.listen_msg(), None);
        let outs = c.link(B, true);
        assert!(!outs.iter().any(|o| matches!(o, AnnounceTo(_, GroupMsg::Listen { .. }))), "{outs:?}");
        // Once it hears, it passes it on.
        c.mail(listen(None, 7));
        assert_eq!(c.listen_msg(), Some(listen(None, 7)));
        c.link(B, false);
        assert!(c.link(B, true).contains(&AnnounceTo(B, listen(None, 7))));
    }

    #[test]
    fn a_choice_heard_before_joining_keeps_its_seq() {
        // The app hands it over as mail when the group starts here.
        let mut c = coordinator();
        c.mail(listen(Some(B), 42));
        assert_eq!(c.listen_msg(), Some(listen(Some(B), 42)));
        c.mail(listen(Some(A), 41));
        assert_eq!(c.listener(), Some(B));
    }

    #[test]
    fn a_link_coming_back_hears_who_listens() {
        let mut c = coordinator();
        c.listen(Some(A));
        c.link(B, false);
        let outs = c.link(B, true);
        assert_eq!(outs[0], AnnounceTo(B, GroupMsg::Start(plan())));
        assert!(outs.contains(&AnnounceTo(B, listen(Some(A), c.listener_seq()))), "{outs:?}");
    }

    #[test]
    fn a_link_coming_back_hears_that_nobody_listens() {
        let mut c = coordinator();
        c.listen(Some(B));
        c.link(B, false);
        c.listen(None);
        let outs = c.link(B, true);
        assert!(outs.contains(&AnnounceTo(B, listen(None, c.listener_seq()))), "{outs:?}");
    }

    #[test]
    fn a_listener_that_leaves_the_plan_is_forgotten() {
        let mut c = coordinator();
        c.listen(Some(B));
        let mut p = plan();
        p.members.retain(|m| m.host != B);
        c.replan(p);
        assert_eq!(c.listener(), None);
    }

    const C: HostId = [3; 32];

    fn place(host: HostId, x: i32, y: i32, w: u32, h: u32) -> GroupPlace {
        GroupPlace { host, name: format!("{}", host[0]), x, y, w, h }
    }

    #[test]
    fn a_button_held_across_two_computers_does_not_stick_at_home() {
        let mut p = plan();
        p.members.push(place(C, 3200, 0, 1920, 1080));
        let mut c = Coordinator::new(A, p, vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        c.screens(C, vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.local(Local::Motion { dx: 0, dy: 0 });
        c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 });
        let left = |down| Local::Button { button: MouseButton::Left, down };
        assert_eq!(
            c.local(left(true)).1,
            vec![Send(B, InputEvent::MouseButton { button: MouseButton::Left, down: true })]
        );
        assert_eq!(c.edge_push(B, Side::Right, 1279, 100), vec![Send(B, InputEvent::ReleaseAll), Enter(C, 0, 150)]);
        // Let go on C: B already let go of it, C never had it, home never saw it.
        assert_eq!(c.local(left(false)), (Verdict::Swallow, vec![]));
        c.mail(GroupMsg::Lead { id: 5, by: B });
        assert_eq!(c.where_(), Where::Home);
        // A click at home is a click (the first touch also says this computer leads again).
        assert_eq!(c.local(left(true)).0, Verdict::Pass);
        assert_eq!(c.local(left(false)), (Verdict::Pass, vec![]));
    }

    #[test]
    fn repeats_of_a_key_held_at_home_stay_home() {
        let mut c = coordinator();
        assert_eq!(c.local(key(Key::ShiftLeft, true)), (Verdict::Pass, vec![]));
        c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 });
        // The system repeats the held key: it stays here, as the key does.
        assert_eq!(c.local(key(Key::ShiftLeft, true)), (Verdict::Swallow, vec![]));
        assert_eq!(c.local(key(Key::ShiftLeft, false)), (Verdict::Pass, vec![]));
    }

    #[test]
    fn a_key_still_held_after_coming_home_lets_go_at_home() {
        let mut c = away();
        c.local(key(Key::ControlLeft, true));
        c.local(key(Key::AltLeft, true));
        c.local(key(Key::Escape, true));
        assert_eq!(c.where_(), Where::Home);
        // Esc still held: its repeats now reach this computer, and so does its release.
        assert_eq!(c.local(key(Key::Escape, true)), (Verdict::Pass, vec![]));
        assert_eq!(c.local(key(Key::Escape, false)), (Verdict::Pass, vec![]));
    }

    #[test]
    fn the_pointer_crosses_by_the_boxes_as_arranged() {
        // This computer has a monitor at the left of its main one; its box spans both.
        let me = vec![ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
        let p =
            GroupPlan { id: 5, owner: None, members: vec![place(A, 0, 0, 3840, 1080), place(B, -1920, 0, 1920, 1080)] };
        let mut c = Coordinator::new(A, p, me);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.local(Local::Motion { dx: 0, dy: 0 });
        assert_eq!(
            c.local(Local::Edge { side: Side::Left, x: -1920, y: 540 }).1,
            vec![Grab(true), Enter(B, 1919, 540)]
        );
        assert_eq!(
            c.edge_push(B, Side::Right, 1919, 540),
            vec![Send(B, InputEvent::ReleaseAll), Warp(-1920, 540), Grab(false)]
        );
    }

    #[test]
    fn a_computer_wider_than_its_box_still_crosses_back() {
        // B was placed with the placeholder size; it really has two monitors.
        let p =
            GroupPlan { id: 5, owner: None, members: vec![place(A, 0, 0, 1920, 1080), place(B, -1920, 0, 1920, 1080)] };
        let mut c = Coordinator::new(A, p, vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 1920, y: 0, w: 1920, h: 1080 }]);
        c.local(Local::Motion { dx: 0, dy: 0 });
        assert_eq!(c.local(Local::Edge { side: Side::Left, x: 0, y: 540 }).1, vec![Grab(true), Enter(B, 3839, 540)]);
        assert_eq!(
            c.edge_push(B, Side::Right, 3839, 540),
            vec![Send(B, InputEvent::ReleaseAll), Warp(0, 540), Grab(false)]
        );
    }

    #[test]
    fn a_plan_without_this_computer_ends_the_group_here() {
        let mut c = away();
        let mut p = plan();
        p.members.retain(|m| m.host != A);
        assert_eq!(
            c.mail(GroupMsg::Start(p)),
            vec![Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false), Ended]
        );
    }

    #[test]
    fn a_lead_from_outside_the_group_is_ignored() {
        let mut c = away();
        assert_eq!(c.mail(GroupMsg::Lead { id: 5, by: [9; 32] }), vec![]);
        assert_eq!(c.where_(), Where::At(B));
    }

    #[test]
    fn a_new_plan_lets_a_refused_computer_back() {
        let mut c = coordinator();
        c.refused(B, "busy".into());
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }), (Verdict::Pass, vec![]));
        c.mail(GroupMsg::Start(plan()));
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 1919, y: 540 }).1, vec![Grab(true), Enter(B, 0, 360)]);
    }

    #[test]
    fn losing_the_capture_brings_the_pointer_home() {
        let mut c = away();
        let (_, outs) = c.local(Local::Lost);
        assert_eq!(outs[..3], [Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)]);
        assert!(matches!(outs[3], Notice(_)));
        assert_eq!(c.where_(), Where::Home);
    }

    #[test]
    fn the_open_sides_are_those_with_a_computer_beyond() {
        let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        // Even before B's screens are known or its link is up: the arrangement decides.
        assert_eq!(c.open_sides(), vec![Side::Right]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        assert_eq!(c.open_sides(), vec![Side::Right]);
        let mut above = plan();
        above.members[1].x = 0;
        above.members[1].y = -720;
        c.replan(above);
        assert_eq!(c.open_sides(), vec![Side::Top]);
    }

    #[test]
    fn an_unavailable_capture_brings_the_pointer_home_and_says_so() {
        let mut c = away();
        let (_, outs) = c.local(Local::Unavailable);
        assert_eq!(outs[..3], [Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)]);
        assert!(matches!(&outs[3], Notice(t) if t.contains("only receives")));
        assert_eq!(c.where_(), Where::Home);
    }

    #[test]
    fn an_unavailable_capture_at_home_says_so_and_takes_no_lead() {
        let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        let (_, outs) = c.local(Local::Unavailable);
        assert!(matches!(&outs[..], [Notice(t)] if t.contains("only receives")), "{outs:?}");
    }

    #[test]
    fn losing_the_capture_at_home_does_nothing() {
        let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
        c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
        // Not a touch either: no one is told this computer leads.
        assert_eq!(c.local(Local::Lost), (Verdict::Pass, vec![]));
    }

    #[test]
    fn this_computers_new_screens_move_its_edges() {
        let mut c = coordinator();
        c.my_screens(vec![ScreenRect { x: 0, y: 0, w: 2560, h: 1440 }]);
        // Half-way down the new screen is half-way down B (with the old 1080 it would be 480).
        assert_eq!(c.local(Local::Edge { side: Side::Right, x: 2559, y: 720 }).1, vec![Grab(true), Enter(B, 0, 360)]);
    }
}
