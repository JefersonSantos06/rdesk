//! A keyboard-and-mouse group from the app: the saved arrangement, the mail this computer's
//! host brings from the others, and who may make this computer join.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use rdesk_common::account::Session;
use rdesk_common::config::{self, format_host_id, parse_host_id};
use rdesk_common::{t, tf};
use rdesk_host::control::GroupMail;
use rdesk_proto::api::Machine;
use rdesk_proto::{GroupMsg, GroupPlace, GroupPlan, Perm};
use serde::{Deserialize, Serialize};

use crate::extend::capture::{self, Capture};
use crate::extend::driver::{self, Running, Setup, State};
use crate::extend::geometry::HostId;

/// Where the arrangement is kept.
const EXTEND_CONFIG: &str = "extend.toml";

/// Mail older than this is not acted on: the group it speaks of is likely over.
const FRESH: Duration = Duration::from_secs(60);

/// The arrangement last started from here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Saved {
    #[serde(default)]
    pub places: Vec<SavedPlace>,
    /// The computer marked "Ouvir aqui": its host ID, as `format_host_id` writes it.
    #[serde(default)]
    pub listener: Option<String>,
}

/// A computer of the arrangement (this one too), where its screens start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedPlace {
    /// Its host ID, as `format_host_id` writes it.
    pub host: String,
    pub x: i32,
    pub y: i32,
    /// Its box's size (0: not known when it was placed).
    #[serde(default)]
    pub w: u32,
    #[serde(default)]
    pub h: u32,
}

/// A box until its computer's screens are known.
pub(super) const PLACEHOLDER: (u32, u32) = (1920, 1080);

impl Saved {
    pub(super) fn load() -> Self {
        config::load_toml(EXTEND_CONFIG).unwrap_or_default()
    }

    pub(super) fn save(&self) -> Result<()> {
        config::ensure_config_dir()?;
        config::save_toml(EXTEND_CONFIG, self)
    }

    /// The computer marked to play the group's sound.
    pub(super) fn listener(&self) -> Option<HostId> {
        self.listener.as_deref().and_then(|l| parse_host_id(l).ok())
    }

    /// Remembers who listens (`None`: nobody), keeping the rest of the saved file.
    pub(super) fn set_listener(at: Option<HostId>) -> Result<()> {
        Self::with_listener(config::load_toml(EXTEND_CONFIG), at)?.save()
    }

    /// `loaded` with the listener set; a file that exists but cannot be read is an error, so
    /// it is never overwritten with an empty arrangement (a missing one starts empty).
    fn with_listener(loaded: Result<Saved>, at: Option<HostId>) -> Result<Saved> {
        let mut saved = loaded?;
        saved.listener = at.as_ref().map(format_host_id);
        Ok(saved)
    }

    /// The arrangement `self` shows, with the listener as saved: the listener changes only
    /// by a choice here ("Ouvir aqui") or the own group's, never by what the panel happens to
    /// show (a listener that is off now, or one from someone else's group that ended).
    pub(super) fn keeping_listener(self) -> Saved {
        Self::with_places(config::load_toml(EXTEND_CONFIG), self.places)
    }

    /// `loaded`'s listener with `places` (an unreadable file: no listener).
    fn with_places(loaded: Result<Saved>, places: Vec<SavedPlace>) -> Saved {
        Saved { places, listener: loaded.ok().and_then(|s| s.listener) }
    }

    /// Where `host` was placed.
    pub(super) fn place(&self, host: &HostId) -> Option<(i32, i32)> {
        self.get(host).map(|p| (p.x, p.y))
    }

    /// The size of `host`'s box (the placeholder when not known).
    pub(super) fn size(&self, host: &HostId) -> (u32, u32) {
        self.get(host).filter(|p| p.w > 0 && p.h > 0).map_or(PLACEHOLDER, |p| (p.w, p.h))
    }

    fn get(&self, host: &HostId) -> Option<&SavedPlace> {
        let id = format_host_id(host);
        self.places.iter().find(|p| p.host == id)
    }

    /// The group as arranged, started by `owner`: this computer, and those placed that are
    /// online now.
    pub(super) fn plan(&self, id: u64, owner: Option<i64>, me: (HostId, String), machines: &[Machine]) -> GroupPlan {
        let (x, y) = self.place(&me.0).unwrap_or((0, 0));
        let (w, h) = self.size(&me.0);
        let mut members = vec![GroupPlace { host: me.0, name: me.1, x, y, w, h }];
        for p in &self.places {
            let Ok(host) = parse_host_id(&p.host) else { continue };
            if host == me.0 || members.iter().any(|m| m.host == host) {
                continue;
            }
            if let Some(m) = machines.iter().find(|m| m.online && parse_host_id(&m.endpoint_id).ok() == Some(host)) {
                let (w, h) = self.size(&host);
                members.push(GroupPlace { host, name: m.name.clone(), x: p.x, y: p.y, w, h });
            }
        }
        GroupPlan { id, owner, members }
    }
}

/// The mail not seen yet: the first call only notes where the mail is (what was there before
/// the app started is not acted on); later ones take what came since, if fresh. A count that
/// went back (the host restarted) starts over.
pub(super) fn new_mail(mail: &[GroupMail], last: &mut Option<u64>, now: SystemTime) -> Vec<GroupMail> {
    let top = mail.iter().map(|m| m.seq).max().unwrap_or(0);
    let Some(seen) = last else {
        *last = Some(top);
        return vec![];
    };
    if top < *seen {
        *seen = 0;
    }
    let from = *seen;
    *seen = (*seen).max(top);
    mail.iter().filter(|m| m.seq > from && now.duration_since(m.at).map_or(true, |age| age <= FRESH)).cloned().collect()
}

/// What to do with a group someone started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Invite {
    /// One of this account's own groups: join at once.
    Join,
    /// Someone else's (or no account to tell): ask the person here.
    Ask { who: String },
}

/// Only a group the signed-in account started, brought by one of its own computers, joins by
/// itself: someone else's could send this keyboard to their computer. (The plan's owner is
/// only what the sender says; with the sender's own account checked by the host, it can make
/// the answer stricter, never looser.)
pub(super) fn invite(mail: &GroupMail, me: Option<i64>) -> Invite {
    let owner = match &mail.msg {
        GroupMsg::Start(plan) => plan.owner,
        _ => None,
    };
    match (mail.from_user, owner, me) {
        (Some(from), Some(owner), Some(me)) if from == me && owner == me => Invite::Join,
        _ => Invite::Ask { who: mail.from.clone() },
    }
}

/// The listed computer that is `host`, if this account may use its keyboard and mouse.
pub(super) fn dialable<'a>(machines: &'a [Machine], host: &HostId) -> Option<&'a Machine> {
    machines
        .iter()
        .find(|m| parse_host_id(&m.endpoint_id).ok().as_ref() == Some(host))
        .filter(|m| m.can_access && m.perms.has(Perm::Input))
}

/// How the app sees itself and its account, for starting a group.
pub(super) struct Here<'a> {
    pub me: HostId,
    pub user: Option<i64>,
    pub session: Option<&'a Session>,
    pub machines: &'a [Machine],
    pub rt: &'a tokio::runtime::Handle,
    /// This account's computers are known (mail waits until they are).
    pub loaded: bool,
    /// Keyboard-and-mouse group sessions into this computer now.
    pub group_sessions: usize,
    /// The person's "swap Cmd and Ctrl" setting.
    pub swap_cmd_ctrl: bool,
    /// Whether another computer of the group drives this computer's pointer, as the host
    /// says at the moment it is asked.
    pub pointer_here: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// What to do with a piece of group mail.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Decision {
    ToGroup(GroupMsg),
    Join(GroupPlan),
    Ask(Pending),
    Forget(u64),
    /// Who listens, for a group not running here (yet): its id, the listener, when chosen.
    Heard(u64, Option<HostId>, u64),
    Ignore,
}

/// What to do with `mail`, given the group running here (its id), the groups that ended here,
/// this computer and the signed-in account.
pub(super) fn decide(mail: &GroupMail, running: Option<u64>, ended: &[u64], me: HostId, user: Option<i64>) -> Decision {
    match &mail.msg {
        // Stopped here or already over: it does not come back.
        GroupMsg::Start(plan) if ended.contains(&plan.id) => Decision::Ignore,
        GroupMsg::Start(plan) if running == Some(plan.id) => Decision::ToGroup(mail.msg.clone()),
        GroupMsg::Start(plan) if plan.members.iter().any(|p| p.host == me) => match invite(mail, user) {
            Invite::Join => Decision::Join(plan.clone()),
            Invite::Ask { who } => Decision::Ask(Pending { who, plan: plan.clone() }),
        },
        GroupMsg::Lead { id, .. } | GroupMsg::Stop { id } if running == Some(*id) => {
            Decision::ToGroup(mail.msg.clone())
        }
        GroupMsg::Stop { id } => Decision::Forget(*id),
        GroupMsg::Listen { id, .. } if ended.contains(id) => Decision::Ignore,
        GroupMsg::Listen { id, .. } if running == Some(*id) => Decision::ToGroup(mail.msg.clone()),
        GroupMsg::Listen { id, at, seq } => Decision::Heard(*id, *at, *seq),
        _ => Decision::Ignore,
    }
}

/// The listener to write to the saved arrangement (`Some(None)`: nobody), when the running
/// group took a new choice: only for a group this account started, and only once its group
/// knows one and its seq moved (a choice it ignored as old leaves the seq, so nothing is
/// written). What came from a group not joined (yet), or someone else's, stays in memory.
/// `last`: the group and seq last written, updated.
pub(super) fn listener_to_save(st: &State, user: Option<i64>, last: &mut Option<(u64, u64)>) -> Option<Option<HostId>> {
    let mine = st.owner.is_some() && st.owner == user;
    if !mine || st.listener_seq == 0 || *last == Some((st.id, st.listener_seq)) {
        return None;
    }
    *last = Some((st.id, st.listener_seq));
    Some(st.listener)
}

/// Keeps `new` (group id, listener, seq) as who listens in a group not joined yet, unless what
/// was heard for that group is as new or newer.
pub(super) fn keep_heard(heard: &mut Option<(u64, Option<HostId>, u64)>, new: (u64, Option<HostId>, u64)) {
    if heard.is_none_or(|(id, _, seq)| id != new.0 || new.2 > seq) {
        *heard = Some(new);
    }
}

/// How long this computer stays in a group no other computer of it is connected to (missed
/// Parar, the others gone): long enough for a dropped link to come back.
const ALONE: Duration = Duration::from_secs(30);

/// Whether the group here has had no one else in it for [`ALONE`]; `since`: when that began.
pub(super) fn alone(since: &mut Option<std::time::Instant>, group_sessions: usize, now: std::time::Instant) -> bool {
    if group_sessions > 0 {
        *since = None;
        return false;
    }
    now.duration_since(*since.get_or_insert(now)) >= ALONE
}

/// How long a group that ended here is remembered, so its late mail does not start it again.
const REMEMBER_ENDED: Duration = Duration::from_secs(600);

/// How long a new group waits for the one it replaces to let go of the keyboard and mouse.
const LET_GO: Duration = Duration::from_secs(2);

/// An invitation waiting for an answer.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Pending {
    pub who: String,
    pub plan: GroupPlan,
}

/// The group in this app.
pub(super) struct Extend {
    running: Option<Running>,
    pub(super) pending: Option<Pending>,
    last: Option<u64>,
    notices: Arc<Mutex<Vec<String>>>,
    ctx: egui::Context,
    /// Groups that ended here, and when.
    ended: Vec<(u64, std::time::Instant)>,
    /// Since when no other computer of the running group is connected here.
    alone_since: Option<std::time::Instant>,
    /// This account's computers and sign-in, as now: the running group dials with them.
    machines: Arc<Mutex<Vec<Machine>>>,
    session: Arc<Mutex<Option<Session>>>,
    /// Who listens, as heard for a group not running here yet: its id, the listener, and
    /// when that was chosen.
    heard: Option<(u64, Option<HostId>, u64)>,
    /// The running group's listener last written to the saved arrangement: its id and seq.
    saved_listener: Option<(u64, u64)>,
}

impl Extend {
    pub(super) fn new(ctx: egui::Context) -> Self {
        Extend {
            running: None,
            pending: None,
            last: None,
            notices: Arc::default(),
            ctx,
            ended: Vec::new(),
            alone_since: None,
            machines: Arc::default(),
            session: Arc::default(),
            heard: None,
            saved_listener: None,
        }
    }

    /// Whether a group runs here.
    pub(super) fn running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.ended())
    }

    pub(super) fn state(&self) -> Option<State> {
        self.running.as_ref().filter(|r| !r.ended()).map(|r| r.state())
    }

    /// Starts `plan` here (from the arrangement, or joining someone's), leaving any other.
    pub(super) fn start(&mut self, plan: GroupPlan, here: &Here) -> Result<()> {
        self.pending = None;
        let id = plan.id;
        if let Some(old) = self.quit() {
            // Its capture lets go of the keyboard and mouse before this one takes them.
            let until = std::time::Instant::now() + LET_GO;
            while !old.ended() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        self.see(here);
        let capture: std::result::Result<Arc<dyn Capture>, String> =
            capture::open().map(Arc::from).map_err(|e| format!("{e:#}"));
        let (machines, session) = (self.machines.clone(), self.session.clone());
        let dial = Box::new(move |p: &GroupPlace| {
            let list = machines.lock().unwrap();
            let m = dialable(&list, &p.host)?;
            crate::agents::machine_opts(session.lock().unwrap().as_ref()?, m).ok()
        });
        let (notices, ctx) = (self.notices.clone(), self.ctx.clone());
        let notify = Box::new(move |text: String| {
            notices.lock().unwrap().push(text);
            ctx.request_repaint();
        });
        let swap_cmd_ctrl = here.swap_cmd_ctrl;
        let setup = Setup {
            me: here.me,
            plan,
            capture,
            dial,
            password: None,
            notify,
            swap_cmd_ctrl,
            pointer_here: here.pointer_here.clone(),
        };
        let running = driver::start(setup, here.rt)?;
        // Who listens was said before this computer joined: apply it as chosen then (a newer
        // choice still wins), without announcing.
        if let Some((_, at, seq)) = self.heard.take_if(|(h, ..)| *h == id) {
            running.mail(GroupMsg::Listen { id, at, seq });
        }
        self.running = Some(running);
        self.alone_since = None;
        Ok(())
    }

    /// Chosen here: `at` plays the group's sound (`None`: nobody), for the running group and
    /// for the next ones.
    pub(super) fn listen(&self, at: Option<HostId>) {
        if let Some(r) = self.running.as_ref().filter(|r| !r.ended()) {
            r.listen(at);
        }
        let _ = Saved::set_listener(at);
    }

    /// The arrangement changed while the group runs.
    pub(super) fn replan(&self, plan: GroupPlan) {
        if let Some(r) = &self.running {
            r.replan(plan);
        }
    }

    /// Parar here: the group ends everywhere.
    pub(super) fn stop(&mut self) {
        if let Some(r) = self.running.take() {
            self.remember_ended(r.state().id);
            r.stop();
        }
    }

    /// This computer leaves the group (the app is closing, or another group replaces it).
    /// Leaves the group running here, if any; returns it, still ending.
    pub(super) fn quit(&mut self) -> Option<Running> {
        let r = self.running.take()?;
        self.remember_ended(r.state().id);
        r.quit();
        Some(r)
    }

    fn remember_ended(&mut self, id: u64) {
        let now = std::time::Instant::now();
        self.ended.retain(|(_, at)| now.duration_since(*at) < REMEMBER_ENDED);
        self.ended.push((id, now));
    }

    /// Joins the group the person here was asked about.
    pub(super) fn accept(&mut self, here: &Here) -> Result<()> {
        match self.pending.take() {
            Some(p) => self.start(p.plan, here),
            None => Ok(()),
        }
    }

    pub(super) fn decline(&mut self) {
        self.pending = None;
    }

    /// The account's computers and sign-in as they are now.
    fn see(&self, here: &Here) {
        *self.machines.lock().unwrap() = here.machines.to_vec();
        *self.session.lock().unwrap() = here.session.cloned();
    }

    /// The host's mail, taken once; returns what to tell the person here.
    pub(super) fn poll(&mut self, mail: &[GroupMail], here: &Here) -> Vec<String> {
        if let Some(id) = self.running.as_ref().filter(|r| r.ended()).map(|r| r.state().id) {
            self.running = None;
            self.remember_ended(id);
        }
        // A new listener the own running group took (from here or another computer) is kept
        // for the next groups. Before this poll's mail, which the group takes only later.
        if let Some(st) = self.state()
            && let Some(at) = listener_to_save(&st, here.user, &mut self.saved_listener)
        {
            let _ = Saved::set_listener(at);
        }
        if self.running.is_some() {
            self.see(here);
            if alone(&mut self.alone_since, here.group_sessions, std::time::Instant::now()) {
                self.quit();
                self.notices.lock().unwrap().push(
                    t!(
                        "The keyboard-and-mouse group ended: no other computer of it is connected here.",
                        "O grupo de teclado e mouse terminou: nenhum outro computador dele está conectado aqui."
                    )
                    .into(),
                );
            }
        }
        // Until this account's computers are known, mail waits (what came before the app
        // started is still set aside on the first call).
        if !here.loaded {
            if self.last.is_none() {
                new_mail(mail, &mut self.last, SystemTime::now());
            }
            return std::mem::take(&mut *self.notices.lock().unwrap());
        }
        for m in new_mail(mail, &mut self.last, SystemTime::now()) {
            let running = self.running.as_ref().map(|r| r.state().id);
            let ended: Vec<u64> = self.ended.iter().map(|(id, _)| *id).collect();
            match decide(&m, running, &ended, here.me, here.user) {
                Decision::ToGroup(msg) => {
                    if let Some(r) = &self.running {
                        r.mail(msg);
                    }
                }
                Decision::Join(plan) => {
                    let names = others(&plan, here.me);
                    match self.start(plan, here) {
                        Ok(()) => self.notices.lock().unwrap().push(tf!(
                            "This computer joined the keyboard-and-mouse group with {names}.",
                            "Este computador entrou no grupo de teclado e mouse com {names}."
                        )),
                        Err(e) => self.notices.lock().unwrap().push(format!("{e:#}")),
                    }
                }
                Decision::Ask(p) => self.pending = Some(p),
                Decision::Forget(id) => {
                    if self.pending.as_ref().is_some_and(|p| p.plan.id == id) {
                        self.pending = None;
                    }
                    self.remember_ended(id);
                }
                Decision::Heard(id, at, seq) => keep_heard(&mut self.heard, (id, at, seq)),
                Decision::Ignore => {}
            }
        }
        std::mem::take(&mut *self.notices.lock().unwrap())
    }
}

/// The other computers of `plan`, by name.
pub(super) fn others(plan: &GroupPlan, me: HostId) -> String {
    plan.members.iter().filter(|m| m.host != me).map(|m| m.name.as_str()).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use rdesk_proto::Perms;

    use super::*;
    use crate::app::computers::sample::machine;

    fn mail(seq: u64, age: u64, from_user: Option<i64>, msg: GroupMsg) -> GroupMail {
        GroupMail { seq, at: SystemTime::now() - Duration::from_secs(age), from: "Ana".into(), from_user, msg }
    }

    /// Sample computers whose IDs are real host IDs (keys), online, with full access.
    fn listed(names: &[&str]) -> Vec<Machine> {
        (1..)
            .map(|id| machine(id, names[0], "linux", "a@b", true, true, false))
            .filter(|m| parse_host_id(&m.endpoint_id).is_ok())
            .zip(names)
            .map(|(m, name)| Machine { name: (*name).into(), ..m })
            .collect()
    }

    fn stop(seq: u64, age: u64) -> GroupMail {
        mail(seq, age, Some(3), GroupMsg::Stop { id: seq })
    }

    #[test]
    fn mail_from_before_the_app_started_is_ignored() {
        let mut last = None;
        assert_eq!(new_mail(&[stop(1, 0), stop(2, 0)], &mut last, SystemTime::now()), vec![]);
        assert_eq!(last, Some(2));
        let mut last = None;
        assert_eq!(new_mail(&[], &mut last, SystemTime::now()), vec![]);
        assert_eq!(last, Some(0));
    }

    #[test]
    fn new_mail_is_taken_once_and_old_mail_is_dropped() {
        let mut last = Some(2);
        let all = [stop(1, 0), stop(2, 0), stop(3, 70), stop(4, 0)];
        assert_eq!(new_mail(&all, &mut last, SystemTime::now()), vec![all[3].clone()]);
        assert_eq!(last, Some(4));
        assert_eq!(new_mail(&all, &mut last, SystemTime::now()), vec![]);
    }

    #[test]
    fn a_host_restart_starts_the_count_over() {
        let mut last = Some(9);
        let all = [stop(1, 0)];
        assert_eq!(new_mail(&all, &mut last, SystemTime::now()), all.to_vec());
        assert_eq!(last, Some(1));
    }

    #[test]
    fn someone_elses_group_asks_first() {
        let start = |from_user| mail(1, 0, from_user, GroupMsg::Start(group(1, Some(3), ME)));
        assert_eq!(invite(&start(Some(9)), Some(3)), Invite::Ask { who: "Ana".into() });
        assert_eq!(invite(&start(None), Some(3)), Invite::Ask { who: "Ana".into() });
        assert_eq!(invite(&start(Some(3)), None), Invite::Ask { who: "Ana".into() });
        assert_eq!(invite(&start(Some(3)), Some(3)), Invite::Join);
    }

    #[test]
    fn members_this_account_cannot_reach_are_not_dialed() {
        let mut list = listed(&["Casa"]);
        let host = parse_host_id(&list[0].endpoint_id).unwrap();
        assert!(dialable(&list, &host).is_some());
        assert!(dialable(&list, &[9; 32]).is_none(), "not listed");
        list[0].perms = Perms::of(&[Perm::Screen]);
        assert!(dialable(&list, &host).is_none(), "no keyboard and mouse there");
        list[0].perms = Perms::ALL;
        list[0].can_access = false;
        assert!(dialable(&list, &host).is_none(), "no access");
    }

    #[test]
    fn the_arrangement_is_saved_and_read_back() {
        let mut list = listed(&["Casa", "Sala"]);
        list[1].online = false;
        let (casa, sala) = (parse_host_id(&list[0].endpoint_id).unwrap(), parse_host_id(&list[1].endpoint_id).unwrap());
        let me = [7; 32];
        let saved = Saved {
            listener: Some(format_host_id(&casa)),
            places: vec![
                SavedPlace { host: format_host_id(&me), x: 10, y: 0, w: 3024, h: 1964 },
                SavedPlace { host: format_host_id(&casa), x: 1930, y: -40, w: 0, h: 0 },
                SavedPlace { host: format_host_id(&sala), x: -1920, y: 0, w: 1920, h: 1080 },
            ],
        };
        let back: Saved = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back, saved);
        // Sala is offline: not in the group.
        assert_eq!(
            back.plan(4, Some(3), (me, "Mac".into()), &list),
            GroupPlan {
                id: 4,
                owner: Some(3),
                members: vec![
                    GroupPlace { host: me, name: "Mac".into(), x: 10, y: 0, w: 3024, h: 1964 },
                    // Not known when placed: the placeholder.
                    GroupPlace { host: casa, name: "Casa".into(), x: 1930, y: -40, w: 1920, h: 1080 },
                ],
            }
        );
    }

    const ME: HostId = [7; 32];

    fn group(id: u64, owner: Option<i64>, with: HostId) -> GroupPlan {
        let place = |host, x| GroupPlace { host, name: "x".into(), x, y: 0, w: 1920, h: 1080 };
        GroupPlan { id, owner, members: vec![place([8; 32], 0), place(with, 1920)] }
    }

    #[test]
    fn a_group_someone_else_started_asks_even_through_my_own_computer() {
        // My other computer joined Bia's group and passes it on: still Bia's.
        let passed_on = mail(1, 0, Some(3), GroupMsg::Start(group(1, Some(9), ME)));
        assert_eq!(invite(&passed_on, Some(3)), Invite::Ask { who: "Ana".into() });
        assert_eq!(
            decide(&passed_on, None, &[], ME, Some(3)),
            Decision::Ask(Pending { who: "Ana".into(), plan: group(1, Some(9), ME) })
        );
    }

    #[test]
    fn a_stopped_group_does_not_come_back() {
        let again = mail(1, 0, Some(3), GroupMsg::Start(group(5, Some(3), ME)));
        assert_eq!(decide(&again, None, &[5], ME, Some(3)), Decision::Ignore);
        // Stop is remembered too, for a group that was only being asked about.
        assert_eq!(decide(&mail(2, 0, Some(9), GroupMsg::Stop { id: 6 }), None, &[], ME, Some(3)), Decision::Forget(6));
    }

    #[test]
    fn a_new_group_from_the_same_account_replaces_the_running_one() {
        let new = mail(1, 0, Some(3), GroupMsg::Start(group(5, Some(3), ME)));
        assert_eq!(decide(&new, Some(4), &[], ME, Some(3)), Decision::Join(group(5, Some(3), ME)));
        // Its own group's mail goes to it, even a plan that leaves this computer out.
        let without = mail(2, 0, Some(3), GroupMsg::Start(group(4, Some(3), [9; 32])));
        assert_eq!(
            decide(&without, Some(4), &[], ME, Some(3)),
            Decision::ToGroup(GroupMsg::Start(group(4, Some(3), [9; 32])))
        );
        let lead = mail(3, 0, Some(3), GroupMsg::Lead { id: 4, by: [8; 32] });
        assert_eq!(decide(&lead, Some(4), &[], ME, Some(3)), Decision::ToGroup(GroupMsg::Lead { id: 4, by: [8; 32] }));
    }

    #[test]
    fn the_group_ends_here_once_no_one_else_is_in_it() {
        let t0 = std::time::Instant::now();
        let mut since = None;
        assert!(!alone(&mut since, 0, t0));
        assert!(!alone(&mut since, 0, t0 + Duration::from_secs(29)));
        // Someone came back: the count starts over.
        assert!(!alone(&mut since, 1, t0 + Duration::from_secs(30)));
        assert!(!alone(&mut since, 0, t0 + Duration::from_secs(31)));
        assert!(alone(&mut since, 0, t0 + Duration::from_secs(62)));
    }

    #[test]
    fn the_listener_is_saved_and_read_back() {
        // Through toml only: the real extend.toml is never written by a test.
        let casa = parse_host_id(&listed(&["Casa"])[0].endpoint_id).unwrap();
        let saved = Saved { places: vec![], listener: Some(format_host_id(&casa)) };
        let back: Saved = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back.listener(), Some(casa));
        let old: Saved = toml::from_str("[[places]]\nhost = \"x\"\nx = 0\ny = 0\n").unwrap();
        assert_eq!(old.listener(), None);
        assert_eq!(Saved::default().listener(), None);
    }

    const B: HostId = [8; 32];

    fn running(id: u64, owner: Option<i64>, listener: Option<HostId>, listener_seq: u64) -> State {
        State {
            id,
            owner,
            at: crate::extend::coordinator::Where::Home,
            leading: false,
            members: vec![],
            listener,
            listener_seq,
            hearing: vec![],
            no_sound: vec![],
        }
    }

    #[test]
    fn only_the_own_running_groups_applied_listener_is_saved() {
        let mut last = None;
        // Not known in the group yet: nothing to save (not even "nobody").
        assert_eq!(listener_to_save(&running(3, Some(7), None, 0), Some(7), &mut last), None);
        assert_eq!(listener_to_save(&running(3, Some(7), Some(B), 10), Some(7), &mut last), Some(Some(B)));
        // Once per change: the group ignoring an old choice leaves its seq, so nothing is written.
        assert_eq!(listener_to_save(&running(3, Some(7), Some(B), 10), Some(7), &mut last), None);
        assert_eq!(listener_to_save(&running(3, Some(7), None, 11), Some(7), &mut last), Some(None));
        // Someone else's group, or no account: kept in memory only.
        let mut last = None;
        assert_eq!(listener_to_save(&running(3, Some(9), Some(B), 10), Some(7), &mut last), None);
        assert_eq!(listener_to_save(&running(3, None, Some(B), 10), Some(7), &mut last), None);
        assert_eq!(listener_to_save(&running(3, Some(7), Some(B), 10), None, &mut last), None);
        // Another group with the same seq is another change.
        let mut last = Some((3, 10));
        assert_eq!(listener_to_save(&running(4, Some(7), Some(B), 10), Some(7), &mut last), Some(Some(B)));
    }

    #[test]
    fn the_newest_listen_heard_before_joining_is_kept() {
        let mut heard = None;
        keep_heard(&mut heard, (3, Some(B), 10));
        keep_heard(&mut heard, (3, None, 9));
        assert_eq!(heard, Some((3, Some(B), 10)), "an older one is ignored");
        keep_heard(&mut heard, (3, None, 10));
        assert_eq!(heard, Some((3, Some(B), 10)), "so is one as old");
        keep_heard(&mut heard, (3, None, 11));
        assert_eq!(heard, Some((3, None, 11)));
        // Another group's replaces it.
        keep_heard(&mut heard, (4, Some(B), 1));
        assert_eq!(heard, Some((4, Some(B), 1)));
    }

    #[test]
    fn a_listen_heard_before_joining_is_applied_with_its_seq() {
        crate::extend::capture::FAKE_HERE.set(true);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut extend = Extend::new(egui::Context::default());
        let here = Here {
            me: ME,
            user: Some(3),
            session: None,
            machines: &[],
            rt: rt.handle(),
            loaded: true,
            group_sessions: 1,
            swap_cmd_ctrl: false,
            pointer_here: Arc::new(|| false),
        };
        extend.poll(&[], &here);
        let listen = mail(1, 0, Some(3), GroupMsg::Listen { id: 5, at: Some(B), seq: 42 });
        let start = mail(2, 0, Some(3), GroupMsg::Start(group(5, Some(3), ME)));
        extend.poll(std::slice::from_ref(&listen), &here);
        assert!(!extend.running());
        extend.poll(&[listen, start], &here);
        assert!(extend.running());
        // No poll from here on: it would save the listener of this account's group to the real
        // extend.toml.
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while extend.state().unwrap().listener_seq != 42 && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = extend.state().unwrap();
        assert_eq!((st.listener, st.listener_seq), (Some(B), 42));
        extend.quit();
    }

    #[test]
    fn the_places_are_saved_keeping_the_saved_listener() {
        let place = SavedPlace { host: format_host_id(&B), x: 1, y: 2, w: 3, h: 4 };
        let file = Saved { places: vec![], listener: Some(format_host_id(&B)) };
        // The panel shows no listener (B is off now, or a group that ended had none): the
        // saved one stays.
        let kept = Saved::with_places(Ok(file), vec![place.clone()]);
        assert_eq!(kept, Saved { places: vec![place.clone()], listener: Some(format_host_id(&B)) });
        let bad: Result<Saved> = toml::from_str::<Saved>("places = 3").map_err(Into::into);
        assert_eq!(Saved::with_places(bad, vec![place.clone()]), Saved { places: vec![place], listener: None });
    }

    #[test]
    fn an_unreadable_arrangement_is_not_overwritten() {
        let bad: Result<Saved> = toml::from_str::<Saved>("places = 3").map_err(Into::into);
        assert!(Saved::with_listener(bad, Some(B)).is_err());
        let set = Saved::with_listener(Ok(Saved::default()), Some(B)).unwrap();
        assert_eq!(set.listener, Some(format_host_id(&B)));
    }

    #[test]
    fn a_listen_for_the_running_group_goes_to_it() {
        assert_eq!(
            decide(&mail(1, 0, Some(7), GroupMsg::Listen { id: 3, at: Some(B), seq: 1 }), Some(3), &[], ME, Some(7)),
            Decision::ToGroup(GroupMsg::Listen { id: 3, at: Some(B), seq: 1 })
        );
    }

    #[test]
    fn a_listen_heard_before_joining_is_kept() {
        assert_eq!(
            decide(&mail(1, 0, Some(7), GroupMsg::Listen { id: 3, at: Some(B), seq: 42 }), None, &[], ME, Some(7)),
            Decision::Heard(3, Some(B), 42)
        );
        // Not for a group that ended here.
        assert_eq!(
            decide(&mail(1, 0, Some(7), GroupMsg::Listen { id: 3, at: Some(B), seq: 1 }), None, &[3], ME, Some(7)),
            Decision::Ignore
        );
    }

    #[test]
    fn mail_waits_for_the_computer_list() {
        crate::extend::capture::FAKE_HERE.set(true);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut extend = Extend::new(egui::Context::default());
        let start = mail(1, 0, Some(3), GroupMsg::Start(group(5, Some(3), ME)));
        let here = |loaded| Here {
            me: ME,
            user: Some(3),
            session: None,
            machines: &[],
            rt: rt.handle(),
            loaded,
            group_sessions: 1,
            swap_cmd_ctrl: false,
            pointer_here: Arc::new(|| false),
        };
        extend.poll(&[], &here(false));
        extend.poll(std::slice::from_ref(&start), &here(false));
        assert!(!extend.running(), "joined before this account's computers were known");
        extend.poll(std::slice::from_ref(&start), &here(true));
        assert!(extend.running());
        extend.quit();
    }
}
