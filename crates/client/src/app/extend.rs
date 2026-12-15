//! A keyboard-and-mouse group from the app: the saved arrangement, the mail this computer's
//! host brings from the others, and who may make this computer join.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use rdesk_common::account::Session;
use rdesk_common::config::{self, format_host_id, parse_host_id};
use rdesk_common::tf;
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
}

/// A computer of the arrangement (this one too), where its screens start.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SavedPlace {
    /// Its host ID, as `format_host_id` writes it.
    pub host: String,
    pub x: i32,
    pub y: i32,
}

impl Saved {
    pub(super) fn load() -> Self {
        config::load_toml(EXTEND_CONFIG).unwrap_or_default()
    }

    pub(super) fn save(&self) -> Result<()> {
        config::ensure_config_dir()?;
        config::save_toml(EXTEND_CONFIG, self)
    }

    /// Where `host` was placed.
    pub(super) fn place(&self, host: &HostId) -> Option<(i32, i32)> {
        let id = format_host_id(host);
        self.places.iter().find(|p| p.host == id).map(|p| (p.x, p.y))
    }

    /// The group as arranged: this computer, and those placed that are online now.
    pub(super) fn plan(&self, id: u64, me: (HostId, String), machines: &[Machine]) -> GroupPlan {
        let (x, y) = self.place(&me.0).unwrap_or((0, 0));
        let mut members = vec![GroupPlace { host: me.0, name: me.1, x, y }];
        for p in &self.places {
            let Ok(host) = parse_host_id(&p.host) else { continue };
            if host == me.0 || members.iter().any(|m| m.host == host) {
                continue;
            }
            if let Some(m) = machines.iter().find(|m| m.online && parse_host_id(&m.endpoint_id).ok() == Some(host)) {
                members.push(GroupPlace { host, name: m.name.clone(), x: p.x, y: p.y });
            }
        }
        GroupPlan { id, members }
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

/// Only the signed-in account's own groups join by themselves: someone else's could send this
/// keyboard to their computer.
pub(super) fn invite(mail: &GroupMail, me: Option<i64>) -> Invite {
    match (mail.from_user, me) {
        (Some(from), Some(me)) if from == me => Invite::Join,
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
}

/// An invitation waiting for an answer.
#[derive(Debug, Clone)]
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
}

impl Extend {
    pub(super) fn new(ctx: egui::Context) -> Self {
        Extend { running: None, pending: None, last: None, notices: Arc::default(), ctx }
    }

    /// Whether a group runs here.
    pub(super) fn running(&self) -> bool {
        self.running.as_ref().is_some_and(|r| !r.ended())
    }

    pub(super) fn state(&self) -> Option<State> {
        self.running.as_ref().filter(|r| !r.ended()).map(|r| r.state())
    }

    /// Starts `plan` here (from the arrangement, or joining someone's).
    pub(super) fn start(&mut self, plan: GroupPlan, here: &Here) -> Result<()> {
        self.pending = None;
        if let Some(r) = self.running.take() {
            r.quit();
        }
        let capture: Option<Arc<dyn Capture>> = capture::open().ok().map(Arc::from);
        let (machines, session) = (here.machines.to_vec(), here.session.cloned());
        let dial = Box::new(move |p: &GroupPlace| {
            let m = dialable(&machines, &p.host)?;
            crate::agents::machine_opts(session.as_ref()?, m).ok()
        });
        let (notices, ctx) = (self.notices.clone(), self.ctx.clone());
        let notify = Box::new(move |text: String| {
            notices.lock().unwrap().push(text);
            ctx.request_repaint();
        });
        let setup = Setup { me: here.me, plan, capture, dial, password: None, notify };
        self.running = Some(driver::start(setup, here.rt)?);
        Ok(())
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
            r.stop();
        }
    }

    /// The app is closing: this computer leaves the group.
    pub(super) fn quit(&mut self) {
        if let Some(r) = self.running.take() {
            r.quit();
        }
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

    /// The host's mail, taken once; returns what to tell the person here.
    pub(super) fn poll(&mut self, mail: &[GroupMail], here: &Here) -> Vec<String> {
        if self.running.as_ref().is_some_and(|r| r.ended()) {
            self.running = None;
        }
        for m in new_mail(mail, &mut self.last, SystemTime::now()) {
            if let Some(r) = &self.running {
                r.mail(m.msg);
                continue;
            }
            let answer = invite(&m, here.user);
            match m.msg {
                GroupMsg::Start(plan) if plan.members.iter().any(|p| p.host == here.me) => match answer {
                    Invite::Join => {
                        let names = others(&plan, here.me);
                        match self.start(plan, here) {
                            Ok(()) => self.notices.lock().unwrap().push(tf!(
                                "This computer joined the keyboard-and-mouse group with {names}.",
                                "Este computador entrou no grupo de teclado e mouse com {names}."
                            )),
                            Err(e) => self.notices.lock().unwrap().push(format!("{e:#}")),
                        }
                    }
                    Invite::Ask { who } => self.pending = Some(Pending { who, plan }),
                },
                GroupMsg::Stop { id } if self.pending.as_ref().is_some_and(|p| p.plan.id == id) => self.pending = None,
                _ => {}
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
        let start = |from_user| mail(1, 0, from_user, GroupMsg::Stop { id: 1 });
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
            places: vec![
                SavedPlace { host: format_host_id(&me), x: 10, y: 0 },
                SavedPlace { host: format_host_id(&casa), x: 1930, y: -40 },
                SavedPlace { host: format_host_id(&sala), x: -1920, y: 0 },
            ],
        };
        let back: Saved = toml::from_str(&toml::to_string(&saved).unwrap()).unwrap();
        assert_eq!(back, saved);
        // Sala is offline: not in the group.
        assert_eq!(
            back.plan(4, (me, "Mac".into()), &list),
            GroupPlan {
                id: 4,
                members: vec![
                    GroupPlace { host: me, name: "Mac".into(), x: 10, y: 0 },
                    GroupPlace { host: casa, name: "Casa".into(), x: 1930, y: -40 },
                ],
            }
        );
    }
}
