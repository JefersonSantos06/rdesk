//! The group running: this computer's capture and one group session to each other computer,
//! wired to the coordinator.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use rdesk_common::{t, tf};
use rdesk_proto::{ExtClient, Feature, GroupMsg, GroupPlace, GroupPlan, InputEvent};
use tokio::sync::mpsc;
use zeroize::Zeroizing;

use super::capture::Capture;
use super::coordinator::{Coordinator, Local, Out, Verdict, Where};
use super::geometry::{HostId, ScreenRect, Side};
use crate::audio::Player;
use crate::conn::{self, AudioEvent, Cmd, ConnectOpts, PasswordAnswer, Status, UiEvent};
use crate::keys;

/// How often this computer's screens are looked at again.
const SCREENS_EVERY: Duration = Duration::from_secs(2);

/// How long mail sent as the group ends has to leave before the sessions close.
const LAST_MAIL: Duration = Duration::from_millis(500);

/// How to reach a computer of the group with this app's account; `None`: not at all.
pub type Dial = Box<dyn Fn(&GroupPlace) -> Option<ConnectOpts> + Send>;

/// What a group needs to run here.
pub struct Setup {
    /// This computer.
    pub me: HostId,
    pub plan: GroupPlan,
    /// This computer's keyboard and mouse; an error (why, as people read it): it only
    /// receives (it never leads, but its sessions still carry the group's mail).
    pub capture: std::result::Result<Arc<dyn Capture>, String>,
    /// How to reach a computer of the group with this app's account; `None`: not at all.
    pub dial: Dial,
    /// The other computers' password (tests only: the app's sessions use tickets).
    pub password: Option<Zeroizing<String>>,
    /// Tell the person here.
    pub notify: Box<dyn Fn(String) + Send + Sync>,
    /// The person's "swap Cmd and Ctrl" setting, for a Mac keyboard typing on other systems.
    pub swap_cmd_ctrl: bool,
    /// Whether another computer of the group drives this computer's pointer now, as the host
    /// here says at this moment: a push at an edge is then that computer's pointer, not a
    /// touch here.
    pub pointer_here: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// A computer of the group, as this one sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Member {
    Me,
    Connecting,
    Up,
    Down,
    /// Not in the group, and why.
    Out(String),
}

#[derive(Debug, Clone)]
pub struct State {
    pub id: u64,
    /// The account that started it.
    pub owner: Option<i64>,
    pub at: Where,
    pub leading: bool,
    pub members: Vec<(HostId, String, Member)>,
    /// The computer that plays the group's sound.
    pub listener: Option<HostId>,
    /// When that was chosen (0: not known here yet).
    pub listener_seq: u64,
    /// The computers whose sound plays here now (empty unless this is the listener).
    pub hearing: Vec<HostId>,
    /// The computers (not this one) that cannot send their sound to the listener, and why.
    pub no_sound: Vec<(HostId, String)>,
}

/// What the members' sessions say about sound, shared with [`Running::state`].
#[derive(Default)]
struct Sound {
    /// Whether this computer plays the group's sound.
    listening: bool,
    hearing: HashSet<HostId>,
    errors: HashMap<HostId, String>,
    /// Each member's features, once its session says.
    features: HashMap<HostId, Vec<Feature>>,
}

impl Sound {
    /// Whether `msg` may go to the member `h` ([`reaches`]).
    fn reaches(&self, h: HostId, msg: &GroupMsg) -> bool {
        reaches(msg, self.features.get(&h).map(Vec::as_slice))
    }
}

/// Whether `msg` may go to a member whose host lists `features` (`None`: not said yet). Who
/// listens goes only to a host that lists [`Feature::GroupSound`]: an older one does not know
/// the message and would end the session's extensions stream on it.
fn reaches(msg: &GroupMsg, features: Option<&[Feature]>) -> bool {
    !matches!(msg, GroupMsg::Listen { .. }) || features.is_some_and(|f| f.contains(&Feature::GroupSound))
}

/// Why a member's sound does not reach the listener, as people read it; `None`: it does, or
/// it is not known yet, or this computer does not listen.
pub(crate) fn no_sound(features: Option<&[Feature]>, listening: bool, error: Option<&str>) -> Option<String> {
    let features = features?;
    if !features.contains(&Feature::GroupSound) {
        return Some(t!("older rdesk version", "versão do rdesk antiga").to_string());
    }
    if !listening {
        return None;
    }
    if !features.contains(&Feature::Audio) {
        return Some(t!("does not let you hear its sound", "não deixa ouvir o som").to_string());
    }
    error.map(str::to_string)
}

enum Ev {
    Member(HostId, UiEvent),
    Outs(Vec<Out>),
    Mail(GroupMsg),
    Replan(GroupPlan),
    Listen(Option<HostId>),
    Stop,
    Quit,
}

type Members = Arc<Mutex<Vec<(HostId, String, Member)>>>;

/// A group running here. Dropping it leaves the group here, as [`Running::quit`].
pub struct Running {
    tx: mpsc::UnboundedSender<Ev>,
    coord: Arc<Mutex<Coordinator>>,
    members: Members,
    sound: Arc<Mutex<Sound>>,
    ended: Arc<AtomicBool>,
}

impl Running {
    /// Mail for this group from another computer.
    pub fn mail(&self, msg: GroupMsg) {
        let _ = self.tx.send(Ev::Mail(msg));
    }

    /// The arrangement changed here.
    pub fn replan(&self, plan: GroupPlan) {
        let _ = self.tx.send(Ev::Replan(plan));
    }

    /// Chosen here: `at` plays the group's sound (`None`: nobody).
    pub fn listen(&self, at: Option<HostId>) {
        let _ = self.tx.send(Ev::Listen(at));
    }

    /// Parar: the group ends everywhere.
    pub fn stop(&self) {
        let _ = self.tx.send(Ev::Stop);
    }

    /// This computer leaves; the others carry on.
    pub fn quit(&self) {
        let _ = self.tx.send(Ev::Quit);
    }

    /// Whether the group is over here.
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    pub fn state(&self) -> State {
        let c = self.coord.lock().unwrap();
        let members = self.members.lock().unwrap().clone();
        let sound = self.sound.lock().unwrap();
        let hearing = members.iter().map(|(h, _, _)| *h).filter(|h| sound.hearing.contains(h)).collect();
        let no_sound = members
            .iter()
            .filter(|(_, _, m)| *m != Member::Me)
            .filter_map(|(h, _, _)| {
                let why = no_sound(
                    sound.features.get(h).map(Vec::as_slice),
                    sound.listening,
                    sound.errors.get(h).map(String::as_str),
                )?;
                Some((*h, why))
            })
            .collect();
        State {
            id: c.plan().id,
            owner: c.plan().owner,
            at: c.where_(),
            leading: c.leading(),
            members,
            listener: c.listener(),
            listener_seq: c.listener_seq(),
            hearing,
            no_sound,
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.tx.send(Ev::Quit);
    }
}

/// Starts the group here.
pub fn start(setup: Setup, rt: &tokio::runtime::Handle) -> Result<Running> {
    let screens = setup.capture.as_ref().map(|c| c.screens()).unwrap_or_default();
    let my_screens = screens.clone();
    let coord = Arc::new(Mutex::new(Coordinator::new(setup.me, setup.plan.clone(), screens)));
    let (tx, rx) = mpsc::unbounded_channel();
    let members: Members = Arc::new(Mutex::new(Vec::new()));
    let ended = Arc::new(AtomicBool::new(false));
    let sound = Arc::new(Mutex::new(Sound::default()));
    let started = setup.capture.and_then(|capture| {
        let (coord, tx, pointer_here) = (coord.clone(), tx.clone(), setup.pointer_here.clone());
        capture
            .start(Box::new(move |ev| {
                // A push at an edge while another computer drives this pointer is that
                // computer's pointer (Wayland shows rdesk no other input to tell them apart).
                if matches!(ev, Local::Edge { .. }) && pointer_here() {
                    return Verdict::Pass;
                }
                let (verdict, outs) = coord.lock().unwrap().local(ev);
                if !outs.is_empty() {
                    let _ = tx.send(Ev::Outs(outs));
                }
                verdict
            }))
            .map(|()| capture)
            .map_err(|e| format!("{e:#}"))
    });
    let capture = match started {
        Ok(capture) => Some(capture),
        Err(why) => {
            (setup.notify)(tf!(
                "This computer only receives in the keyboard-and-mouse group: {why}",
                "Este computador só recebe no grupo de teclado e mouse: {why}"
            ));
            None
        }
    };
    let mut driver = Driver {
        me: setup.me,
        capture,
        my_screens,
        swap_cmd_ctrl: setup.swap_cmd_ctrl,
        sides: None,
        os: HashMap::new(),
        dial: setup.dial,
        password: setup.password,
        notify: setup.notify,
        coord: coord.clone(),
        members: members.clone(),
        sound: sound.clone(),
        players: HashMap::new(),
        sessions: HashMap::new(),
        tx: tx.clone(),
        ended: ended.clone(),
    };
    members.lock().unwrap().push((setup.me, name_of(&setup.plan, setup.me), Member::Me));
    let _guard = rt.enter();
    driver.sync();
    driver.tell_sides();
    rt.spawn(driver.run(rx));
    Ok(Running { tx, coord, members, sound, ended })
}

fn name_of(plan: &GroupPlan, h: HostId) -> String {
    plan.members.iter().find(|m| m.host == h).map(|m| m.name.clone()).unwrap_or_default()
}

struct Driver {
    me: HostId,
    capture: Option<Arc<dyn Capture>>,
    /// This computer's screens, as last told to the coordinator.
    my_screens: Vec<ScreenRect>,
    swap_cmd_ctrl: bool,
    /// The sides last told to the capture.
    sides: Option<Vec<Side>>,
    /// Each member's system, once its session says.
    os: HashMap<HostId, String>,
    dial: Dial,
    password: Option<Zeroizing<String>>,
    notify: Box<dyn Fn(String) + Send + Sync>,
    coord: Arc<Mutex<Coordinator>>,
    members: Members,
    sound: Arc<Mutex<Sound>>,
    /// The player of each member's sound.
    players: HashMap<HostId, Arc<Player>>,
    sessions: HashMap<HostId, conn::Handle>,
    tx: mpsc::UnboundedSender<Ev>,
    ended: Arc<AtomicBool>,
}

impl Driver {
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<Ev>) {
        let mut tick = tokio::time::interval(SCREENS_EVERY);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let ev = tokio::select! {
                ev = rx.recv() => match ev {
                    Some(ev) => ev,
                    None => return,
                },
                _ = tick.tick() => {
                    self.check_my_screens();
                    self.tell_sides();
                    continue;
                }
            };
            // A new plan tries again the computers that were out of the old one.
            let new_plan = matches!(ev, Ev::Replan(_) | Ev::Mail(GroupMsg::Start(_)));
            let outs = match ev {
                Ev::Member(h, ev) => self.member(h, ev),
                Ev::Outs(outs) => outs,
                Ev::Mail(msg) => self.coord.lock().unwrap().mail(msg),
                Ev::Replan(plan) => self.coord.lock().unwrap().replan(plan),
                Ev::Listen(at) => self.coord.lock().unwrap().listen(at),
                Ev::Stop => self.coord.lock().unwrap().stop(),
                Ev::Quit => self.coord.lock().unwrap().quit(),
            };
            let over = self.run_outs(outs);
            if over {
                self.end().await;
                return;
            }
            if new_plan {
                self.members.lock().unwrap().retain(|(_, _, s)| !matches!(s, Member::Out(_)));
                self.tell_sides();
            }
            self.sync();
            self.sync_listening();
        }
    }

    /// Turns the sound on or off in every session when this computer became the listener, or
    /// stopped being it.
    fn sync_listening(&mut self) {
        let wanted = self.coord.lock().unwrap().listener() == Some(self.me);
        {
            let mut sound = self.sound.lock().unwrap();
            if sound.listening == wanted {
                return;
            }
            sound.listening = wanted;
            if !wanted {
                sound.errors.clear();
            }
        }
        for s in self.sessions.values() {
            let _ = s.cmd.send(Cmd::Audio(wanted));
        }
    }

    /// A member's player ends: its sound stops here.
    fn drop_player(&mut self, h: HostId) {
        if let Some(p) = self.players.remove(&h) {
            p.sink()(AudioEvent::Stop);
        }
        let mut sound = self.sound.lock().unwrap();
        sound.hearing.remove(&h);
        sound.errors.remove(&h);
        sound.features.remove(&h);
    }

    /// Tells the capture which sides have a computer beyond, when that changed.
    fn tell_sides(&mut self) {
        let Some(c) = &self.capture else { return };
        let now = self.coord.lock().unwrap().open_sides();
        if self.sides.as_ref() != Some(&now) {
            c.sides(now.clone());
            self.sides = Some(now);
        }
    }

    /// A monitor plugged in or out here: the coordinator crosses by the screens as they are.
    fn check_my_screens(&mut self) {
        let Some(c) = &self.capture else { return };
        let now = c.screens();
        if !now.is_empty() && now != self.my_screens {
            self.coord.lock().unwrap().my_screens(now.clone());
            self.my_screens = now;
        }
    }

    /// What a member's session says, for the coordinator.
    fn member(&mut self, h: HostId, ev: UiEvent) -> Vec<Out> {
        let mut c = self.coord.lock().unwrap();
        match ev {
            UiEvent::Connected(info) => {
                self.os.insert(h, info.os);
                vec![]
            }
            UiEvent::Status(Status::Connected { .. }) => {
                self.set(h, Member::Up);
                c.link(h, true)
            }
            UiEvent::Status(Status::Reconnecting | Status::Retrying(_)) | UiEvent::Reconnecting { .. } => {
                if self.state(h) == Some(Member::Up) {
                    self.set(h, Member::Down);
                    c.link(h, false)
                } else {
                    vec![]
                }
            }
            UiEvent::Extensions(features) => {
                let tells = features.contains(&Feature::GroupSound);
                self.sound.lock().unwrap().features.insert(h, features);
                // Who listens, to a computer that only now says it knows (if known here).
                match c.listen_msg() {
                    Some(msg) if tells => vec![Out::AnnounceTo(h, msg)],
                    _ => vec![],
                }
            }
            UiEvent::GroupScreens { rects, .. } => {
                c.screens(h, rects);
                vec![]
            }
            UiEvent::EdgePush { side, x, y } => c.edge_push(h, side, x, y),
            UiEvent::Fatal(why) => {
                self.set(h, Member::Out(why.clone()));
                self.sessions.remove(&h);
                drop(c);
                self.drop_player(h);
                let mut c = self.coord.lock().unwrap();
                c.refused(h, why)
            }
            _ => vec![],
        }
    }

    fn state(&self, h: HostId) -> Option<Member> {
        self.members.lock().unwrap().iter().find(|(m, _, _)| *m == h).map(|(_, _, s)| s.clone())
    }

    fn set(&self, h: HostId, state: Member) {
        if let Some(m) = self.members.lock().unwrap().iter_mut().find(|(m, _, _)| *m == h) {
            m.2 = state;
        }
    }

    /// One session to each computer of the plan, and none to those no longer in it.
    fn sync(&mut self) {
        let plan = self.coord.lock().unwrap().plan().clone();
        let gone: Vec<HostId> = self
            .members
            .lock()
            .unwrap()
            .iter()
            .map(|(h, _, _)| *h)
            .filter(|h| *h != self.me && !plan.members.iter().any(|m| m.host == *h))
            .collect();
        for h in gone {
            if let Some(s) = self.sessions.remove(&h) {
                let _ = s.cmd.send(Cmd::Quit);
            }
            self.drop_player(h);
            self.members.lock().unwrap().retain(|(m, _, _)| *m != h);
        }
        for place in &plan.members {
            if place.host == self.me || self.state(place.host).is_some() {
                continue;
            }
            let state = self.dial_one(place);
            self.members.lock().unwrap().push((place.host, place.name.clone(), state));
        }
    }

    fn dial_one(&mut self, place: &GroupPlace) -> Member {
        let h = place.host;
        let Some(opts) = (self.dial)(place) else {
            let why = t!("not reachable with your account", "fora do alcance da sua conta").to_string();
            let outs = self.coord.lock().unwrap().refused(h, why.clone());
            self.run_outs(outs);
            return Member::Out(why);
        };
        let mut opts = crate::input_only::connect_opts(opts);
        opts.group = true;
        opts.clipboard = true;
        // After `input_only::connect_opts`, which clears them: a group session may hear.
        let player = Arc::new(Player::default());
        self.players.insert(h, player.clone());
        let (sound, sink) = (self.sound.clone(), player.sink());
        opts.audio = Some(Arc::new(move |ev| {
            {
                let mut sound = sound.lock().unwrap();
                match &ev {
                    AudioEvent::Start { .. } => {
                        sound.hearing.insert(h);
                        sound.errors.remove(&h);
                    }
                    AudioEvent::Stop => {
                        sound.hearing.remove(&h);
                    }
                    AudioEvent::Error(why) => {
                        sound.errors.insert(h, why.clone());
                    }
                    AudioEvent::Packet(_) => {}
                }
            }
            sink(ev);
        }));
        opts.extensions.audio = self.sound.lock().unwrap().listening;
        let (tx, password) = (self.tx.clone(), self.password.clone());
        let handle = conn::spawn(opts, move |ev| {
            if let UiEvent::PasswordNeeded { reply, .. } = &ev {
                reply.send(password.clone().map(|password| PasswordAnswer { password, remember: false }));
                return;
            }
            let _ = tx.send(Ev::Member(h, ev));
        });
        self.sessions.insert(h, handle);
        Member::Connecting
    }

    fn send(&self, h: HostId, cmd: Cmd) {
        let cmd = match cmd {
            Cmd::Input(InputEvent::Key { key, down }) => {
                let os = self.os.get(&h).map_or("", String::as_str);
                Cmd::Input(InputEvent::Key {
                    key: keys::for_host(key, std::env::consts::OS, os, self.swap_cmd_ctrl),
                    down,
                })
            }
            other => other,
        };
        if let Some(s) = self.sessions.get(&h) {
            let _ = s.cmd.send(cmd);
        }
    }

    /// Does what the coordinator said; `true` when the group is over here.
    fn run_outs(&mut self, outs: Vec<Out>) -> bool {
        let mut over = false;
        for out in outs {
            match out {
                Out::Send(h, ev) => self.send(h, Cmd::Input(ev)),
                Out::Enter(h, x, y) => {
                    self.send(h, Cmd::Ext(ExtClient::EnterAt { x, y }));
                    if let Some(c) = &self.capture {
                        let (caps, num) = c.locks();
                        self.send(h, Cmd::Ext(ExtClient::Locks { caps, num: Some(num) }));
                    }
                }
                Out::Grab(on) => {
                    if let Some(c) = &self.capture {
                        c.grab(on);
                    }
                }
                Out::Warp(x, y) => {
                    if let Some(c) = &self.capture {
                        c.warp(x, y);
                    }
                }
                Out::Announce(msg) => {
                    let sound = self.sound.lock().unwrap();
                    let up: Vec<HostId> = self
                        .members
                        .lock()
                        .unwrap()
                        .iter()
                        .filter(|(_, _, s)| *s == Member::Up)
                        .map(|(h, _, _)| *h)
                        .filter(|h| sound.reaches(*h, &msg))
                        .collect();
                    drop(sound);
                    for h in up {
                        self.send(h, Cmd::Ext(ExtClient::Group(msg.clone())));
                    }
                }
                Out::AnnounceTo(h, msg) => {
                    if self.sound.lock().unwrap().reaches(h, &msg) {
                        self.send(h, Cmd::Ext(ExtClient::Group(msg)));
                    }
                }
                Out::Notice(text) => (self.notify)(text),
                Out::Ended => over = true,
            }
        }
        over
    }

    /// The group is over here: input back, the last mail out, the sessions closed.
    async fn end(&mut self) {
        if let Some(c) = &self.capture {
            c.stop();
        }
        self.ended.store(true, Ordering::SeqCst);
        tokio::time::sleep(LAST_MAIL).await;
        for (_, s) in self.sessions.drain() {
            let _ = s.cmd.send(Cmd::Quit);
        }
        for h in self.players.keys().copied().collect::<Vec<_>>() {
            self.drop_player(h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_sound_says_why() {
        use Feature::*;
        assert_eq!(no_sound(None, true, None), None); // not known yet
        assert_eq!(no_sound(Some(&[Group, GroupMail]), false, None).as_deref(), Some("older rdesk version"));
        assert_eq!(no_sound(Some(&[GroupSound]), true, None).as_deref(), Some("does not let you hear its sound"));
        assert_eq!(no_sound(Some(&[GroupSound]), false, None), None); // only matters to the listener
        assert_eq!(
            no_sound(Some(&[GroupSound, Audio]), true, Some("needs macOS 13")).as_deref(),
            Some("needs macOS 13")
        );
        assert_eq!(no_sound(Some(&[GroupSound, Audio]), true, None), None);
    }

    #[test]
    fn who_listens_reaches_only_hosts_that_know_it() {
        use Feature::*;
        let listen = GroupMsg::Listen { id: 1, at: None, seq: 1 };
        assert!(reaches(&listen, Some(&[Group, GroupMail, GroupSound])));
        assert!(!reaches(&listen, Some(&[Group, GroupMail])), "an older host");
        assert!(!reaches(&listen, None), "not said yet");
        // The rest of the group's mail goes to every host.
        assert!(reaches(&GroupMsg::Stop { id: 1 }, Some(&[Group, GroupMail])));
        assert!(reaches(&GroupMsg::Stop { id: 1 }, None));
    }

    const A: HostId = [1; 32];
    const NEW: HostId = [2; 32];
    const OLD: HostId = [3; 32];

    /// A driver for this computer (A) with two members up, a new host and an old one, whose
    /// sessions' commands come out of the receivers.
    fn driver() -> (Driver, HashMap<HostId, mpsc::UnboundedReceiver<Cmd>>) {
        let place = |host: HostId, x| GroupPlace { host, name: format!("{}", host[0]), x, y: 0, w: 1920, h: 1080 };
        let plan = GroupPlan { id: 5, owner: None, members: vec![place(A, 0), place(NEW, 1920), place(OLD, -1920)] };
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut sessions = HashMap::new();
        let mut cmds = HashMap::new();
        for h in [NEW, OLD] {
            let (cmd, rx) = mpsc::unbounded_channel();
            let mut handle = conn::test_handle();
            handle.cmd = cmd;
            sessions.insert(h, handle);
            cmds.insert(h, rx);
        }
        let members = vec![(A, "1".into(), Member::Me), (NEW, "2".into(), Member::Up), (OLD, "3".into(), Member::Up)];
        let driver = Driver {
            me: A,
            capture: None,
            my_screens: vec![],
            swap_cmd_ctrl: false,
            sides: None,
            os: HashMap::new(),
            dial: Box::new(|_| None),
            password: None,
            notify: Box::new(|_| {}),
            coord: Arc::new(Mutex::new(Coordinator::new(A, plan, vec![]))),
            members: Arc::new(Mutex::new(members)),
            sound: Arc::default(),
            players: HashMap::new(),
            sessions,
            tx,
            ended: Arc::default(),
        };
        (driver, cmds)
    }

    /// The group mail sent to a session so far.
    fn mail(rx: &mut mpsc::UnboundedReceiver<Cmd>) -> Vec<GroupMsg> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                Cmd::Ext(ExtClient::Group(msg)) => Some(msg),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_old_host_never_gets_who_listens() {
        use Feature::*;
        let (mut d, mut cmds) = driver();
        let outs = d.member(NEW, UiEvent::Extensions(vec![Group, GroupMail, GroupSound]));
        assert_eq!(outs, vec![], "nothing known to tell yet");
        assert_eq!(d.member(OLD, UiEvent::Extensions(vec![Group, GroupMail])), vec![]);
        // Chosen here: announced to the whole group, and to each member.
        let outs = d.coord.lock().unwrap().listen(Some(A));
        let listen = outs[0].clone();
        let Out::Announce(msg) = &listen else { panic!("{outs:?}") };
        d.run_outs(vec![
            listen.clone(),
            Out::AnnounceTo(OLD, msg.clone()),
            Out::AnnounceTo(NEW, msg.clone()),
            Out::Announce(GroupMsg::Stop { id: 5 }),
        ]);
        assert_eq!(mail(cmds.get_mut(&NEW).unwrap()), vec![msg.clone(), msg.clone(), GroupMsg::Stop { id: 5 }]);
        assert_eq!(mail(cmds.get_mut(&OLD).unwrap()), vec![GroupMsg::Stop { id: 5 }], "only what it knows");
        // A session saying its features again: only the new host hears who listens.
        let outs = d.member(OLD, UiEvent::Extensions(vec![Group, GroupMail]));
        assert_eq!(outs, vec![]);
        let outs = d.member(NEW, UiEvent::Extensions(vec![Group, GroupMail, GroupSound]));
        assert_eq!(outs, vec![Out::AnnounceTo(NEW, msg.clone())]);
        // A link coming up announces to it too: dropped for the old host.
        let outs = d.coord.lock().unwrap().link(OLD, true);
        d.run_outs(outs);
        assert_eq!(mail(cmds.get_mut(&OLD).unwrap()), vec![GroupMsg::Start(d.coord.lock().unwrap().plan().clone())]);
    }
}
