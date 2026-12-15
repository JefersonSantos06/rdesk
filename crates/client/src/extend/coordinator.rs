//! The group's coordinator: it takes this computer's physical input and what the other
//! computers say, and answers with what to do. No input or network here: the driver runs it.

use std::collections::{HashMap, HashSet};

use rdesk_common::tf;
use rdesk_proto::{GroupMsg, GroupPlan, InputEvent, Key, MouseButton};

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
    ctrl: [bool; 2],
    alt: [bool; 2],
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
            ctrl: [false; 2],
            alt: [false; 2],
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

    /// This computer's physical input.
    pub fn local(&mut self, ev: Local) -> (Verdict, Vec<Out>) {
        if self.ended {
            return (Verdict::Pass, vec![]);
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
            GroupMsg::Lead { id, by } if id == self.plan.id && by != self.me => {
                self.leading = false;
                self.home()
            }
            GroupMsg::Stop { id } if id == self.plan.id => self.end(None),
            _ => vec![],
        }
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

    /// A new plan for the same group; the pointer comes home if its computer left it.
    fn take_plan(&mut self, plan: GroupPlan) -> Vec<Out> {
        self.plan = plan;
        match self.at {
            Where::At(h) if !self.plan.members.iter().any(|m| m.host == h) => self.come_back(h),
            _ => vec![],
        }
    }

    fn at_home(&mut self, ev: Local) -> (Verdict, Vec<Out>) {
        let release = match ev {
            Local::Key { key, down: false } => Some(Held::Key(key)),
            Local::Button { button, down: false } => Some(Held::Button(button)),
            _ => None,
        };
        if let Some(held) = release
            && let Some(i) = self.orphans.iter().position(|h| *h == held)
        {
            self.orphans.swap_remove(i);
            return (Verdict::Swallow, vec![]);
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
            Local::Edge { .. } => vec![],
            Local::Scroll { dx, dy } => vec![Out::Send(h, InputEvent::Scroll { dx, dy })],
            Local::Key { key: Key::Escape, down: true } if self.ctrl.contains(&true) && self.alt.contains(&true) => {
                self.orphans.push(Held::Key(Key::Escape));
                return (Verdict::Swallow, self.come_back(h));
            }
            Local::Key { key, down } => return self.held(h, Held::Key(key), down, InputEvent::Key { key, down }),
            Local::Button { button, down } => {
                return self.held(h, Held::Button(button), down, InputEvent::MouseButton { button, down });
            }
        };
        (Verdict::Swallow, outs)
    }

    /// A key or button away: its release goes where it was pressed.
    fn held(&mut self, h: HostId, held: Held, down: bool, ev: InputEvent) -> (Verdict, Vec<Out>) {
        if down {
            if !self.sent.contains(&held) {
                self.sent.push(held);
            }
            return (Verdict::Swallow, vec![Out::Send(h, ev)]);
        }
        match self.sent.iter().position(|s| *s == held) {
            Some(i) => {
                self.sent.swap_remove(i);
                (Verdict::Swallow, vec![Out::Send(h, ev)])
            }
            // Pressed here before the pointer left: let go here.
            None => (Verdict::Pass, vec![]),
        }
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
        self.orphans.append(&mut self.sent);
    }

    fn reachable(&self, h: &HostId) -> bool {
        *h == self.me
            || (self.plan.members.iter().any(|m| m.host == *h)
                && !self.down.contains(h)
                && !self.out.contains_key(h)
                && self.screens.contains_key(h))
    }

    fn cross(&self, from: HostId, side: Side, at: (i32, i32)) -> Crossing {
        let layout: Vec<Placed> = self
            .plan
            .members
            .iter()
            .map(|m| Placed {
                host: m.host,
                origin: (m.x, m.y),
                screens: self.screens.get(&m.host).cloned().unwrap_or_else(|| vec![UNKNOWN]),
            })
            .collect();
        cross(&layout, from, side, at, &|h| self.reachable(h))
    }

    fn name(&self, h: HostId) -> String {
        self.plan.members.iter().find(|m| m.host == h).map(|m| m.name.clone()).unwrap_or_default()
    }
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
    use rdesk_proto::GroupPlace;

    pub(super) const A: HostId = [1; 32];
    pub(super) const B: HostId = [2; 32];

    pub(super) fn plan() -> GroupPlan {
        GroupPlan {
            id: 5,
            members: vec![
                GroupPlace { host: A, name: "Mac".into(), x: 0, y: 0 },
                GroupPlace { host: B, name: "Casa".into(), x: 1920, y: 0 },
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
}
