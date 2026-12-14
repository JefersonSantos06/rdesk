//! Machines, groups, sharing and who may access what.
//!
//! What a user may do on a machine is a [`Grant`]: permissions ([`Perms`]), whether the
//! person at the computer must agree first, and until when it holds as it is. The owner and
//! the co-managers may do everything; "everyone" gives every user the machine's
//! `everyone_profile`; "shared" gives each user what their shares grant (directly or
//! through groups). A share names an access profile ([`Profile`]: permissions, asking,
//! hours) and may end at a given time. Several shares add up ([`Grant::combine`]).
//! System admins see every machine but follow the same rule to access one.
//!
//! When a change takes access away (or narrows it, or starts asking), a revocation is
//! recorded for that machine and user: the host refuses the user's older tickets (they last
//! at most 12 h, so revocations older than that are dropped) and ends their session. Shares
//! that end and profiles' hours change access with time alone: [`Db::timed_tick`] finds
//! those changes.
//!
//! In a group, each member has [`GroupPerms`]: what they may do in the group itself (add and
//! remove people and computers, change roles, rename, delete). A group keeps at least one
//! member with all of them (an admin).

use std::collections::{HashMap, HashSet};

use anyhow::{Result, bail};
use rdesk_proto::api::{AccessRecord, HistoryEntry, Hours, Profile, SetProfile, ShareRole, ShareSpec, Visibility};
use rdesk_proto::{GroupPerms, Perms};
use rusqlite::{OptionalExtension, params};

use crate::db::{Db, hash_token, now, random_token};

pub fn visibility_str(v: Visibility) -> &'static str {
    match v {
        Visibility::Private => "private",
        Visibility::Shared => "shared",
        Visibility::Everyone => "everyone",
    }
}

pub(crate) fn parse_visibility(s: &str) -> Visibility {
    match s {
        "shared" => Visibility::Shared,
        "everyone" => Visibility::Everyone,
        _ => Visibility::Private,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MachineRow {
    pub id: i64,
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    pub owner_id: i64,
    pub visibility: Visibility,
    pub addrs: Vec<String>,
    pub in_session: bool,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    /// Direct access (own password/key on the LAN) is on, as the host last reported.
    pub direct: bool,
    /// The rdesk version it last reported.
    pub version: String,
    pub ring: rdesk_proto::api::Ring,
    /// Its network cards on local networks (for Wake-on-LAN).
    pub macs: Vec<String>,
    /// The profile everyone gets with [`Visibility::Everyone`].
    pub everyone_profile: i64,
    /// Its host applies detailed permissions (see `AgentSync::perms_rev`).
    pub perms_rev: u16,
    /// The app on it may open sessions on other computers.
    pub opens_sessions: bool,
    /// The profile AI agents get there (0: off).
    pub agent_profile: i64,
    /// What its host lets agents do at most (`None`: it refuses them).
    pub agent_cap: Option<Perms>,
    /// Its host knows agents (0: an older one).
    pub agents_rev: u16,
}

/// "aa:bb:cc:dd:ee:ff".
pub fn is_mac(s: &str) -> bool {
    s.len() == 17
        && s.split(':').count() == 6
        && s.split(':').all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
}

impl MachineRow {
    fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        let addrs: String = r.get("addrs")?;
        let vis: String = r.get("visibility")?;
        Ok(Self {
            id: r.get("id")?,
            endpoint_id: r.get("endpoint_id")?,
            name: r.get("name")?,
            os: r.get("os")?,
            owner_id: r.get("owner_id")?,
            visibility: parse_visibility(&vis),
            addrs: addrs.split(',').filter(|a| !a.is_empty()).map(str::to_string).collect(),
            in_session: r.get("in_session")?,
            created_at: r.get("created_at")?,
            last_seen: r.get("last_seen")?,
            direct: r.get("direct_access")?,
            version: r.get("version")?,
            ring: if r.get::<_, String>("update_ring")? == "test" {
                rdesk_proto::api::Ring::Test
            } else {
                rdesk_proto::api::Ring::All
            },
            macs: r.get::<_, String>("macs")?.split(',').filter(|a| !a.is_empty()).map(str::to_string).collect(),
            everyone_profile: r.get("everyone_profile")?,
            perms_rev: r.get("perms_rev")?,
            opens_sessions: r.get("opens_sessions")?,
            agent_profile: r.get("agent_profile")?,
            agent_cap: r.get::<_, Option<String>>("agent_cap")?.map(|t| Perms::parse(&t)),
            agents_rev: r.get("agents_rev")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GroupRow {
    pub id: i64,
    pub name: String,
    /// `(user_id, what they may do in the group)`.
    pub members: Vec<(i64, GroupPerms)>,
}

impl GroupRow {
    /// What `user` may do in the group (nothing when not a member).
    pub fn perms_of(&self, user: i64) -> GroupPerms {
        self.members.iter().find(|(u, _)| *u == user).map_or(GroupPerms::NONE, |(_, p)| *p)
    }

    pub fn is_member(&self, user: i64) -> bool {
        self.members.iter().any(|(u, _)| *u == user)
    }
}

/// What one user may do on one machine at a given time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grant {
    pub perms: Perms,
    /// The person at the computer must agree before each session.
    pub ask: bool,
    /// It may change then (a share ends, or a profile's hours do): tickets do not outlast it.
    pub until: Option<i64>,
}

impl Grant {
    pub const NONE: Grant = Grant { perms: Perms::NONE, ask: false, until: None };
    pub const FULL: Grant = Grant { perms: Perms::ALL, ask: false, until: None };

    pub fn is_none(self) -> bool {
        self.perms.is_none()
    }

    /// Nothing `old` allowed is lost, and nothing that went without asking now asks.
    pub fn keeps(self, old: Grant) -> bool {
        self.perms.covers(old.perms) && (!self.ask || old.ask || old.perms.is_none())
    }

    /// Several grants together add up. Asking is needed only when the grants that ask give
    /// more than those that do not; then it covers everything.
    pub fn combine(parts: &[Grant]) -> Grant {
        let free = parts.iter().filter(|g| !g.ask).fold(Perms::NONE, |a, g| a.union(g.perms));
        let asking = parts.iter().filter(|g| g.ask).fold(Perms::NONE, |a, g| a.union(g.perms));
        let (perms, ask) = if free.covers(asking) { (free, false) } else { (free.union(asking), true) };
        // It changes when a part with an end ends, unless what never ends gives it all anyway.
        let lasting = parts.iter().filter(|g| g.until.is_none() && !g.ask).fold(Perms::NONE, |a, g| a.union(g.perms));
        let until = if lasting.covers(perms) && !ask {
            None
        } else {
            parts.iter().filter(|g| !g.is_none()).filter_map(|g| g.until).min()
        };
        Grant { perms, ask, until }
    }

    /// What a profile gives at `t` through a share that ends at `ends` (nothing outside its
    /// hours or after the end).
    pub(crate) fn of_profile(p: &Profile, ends: Option<i64>, t: i64) -> Grant {
        if ends.is_some_and(|e| e <= t) {
            return Grant::NONE;
        }
        let mut until = ends;
        if let Some(h) = p.hours {
            let Some((_, end)) = h.window_at(t) else { return Grant::NONE };
            until = Some(until.map_or(end, |u| u.min(end)));
        }
        Grant { perms: p.perms, ask: p.ask, until }
    }

    /// What a host with `perms_rev` applies of it, and whether that is less. Hosts before
    /// detailed permissions only know the coarse access ([`Perms::legacy`]), and cannot be
    /// made to ask: an asking grant gives nothing there.
    pub fn on_host(self, perms_rev: u16) -> (Perms, bool) {
        if perms_rev >= rdesk_proto::api::PERMS_REV || self.is_none() {
            return (self.perms, false);
        }
        if self.ask {
            return (Perms::NONE, true);
        }
        let p = Perms::from_access(self.perms.legacy());
        (p, p != self.perms)
    }

    /// The ticket's text for a host with `perms_rev`.
    pub fn ticket_text(self, perms_rev: u16) -> String {
        if perms_rev >= rdesk_proto::api::PERMS_REV {
            self.perms.ticket_text(self.ask)
        } else {
            self.perms.legacy().to_text()
        }
    }
}

/// What each user may do on each machine before a change, to find who lost access after it.
pub type Snapshot = HashMap<i64, HashMap<i64, Grant>>;

fn hours_text(h: Option<Hours>) -> String {
    h.map(|h| serde_json::to_string(&h).unwrap_or_default()).unwrap_or_default()
}

fn profile_from_row(r: &rusqlite::Row) -> rusqlite::Result<Profile> {
    let builtin = r.get::<_, Option<String>>("builtin")?.and_then(|b| ShareRole::parse(&b));
    let hours: String = r.get("hours")?;
    Ok(Profile {
        id: r.get("id")?,
        name: r.get("name")?,
        // The built-in ones always mean what the roles meant.
        perms: match builtin {
            Some(role) => role.perms(),
            None => Perms::parse(&r.get::<_, String>("perms")?),
        },
        ask: r.get("ask")?,
        hours: serde_json::from_str(&hours).ok(),
        builtin,
    })
}

fn clean_hours(h: Option<Hours>) -> Result<Option<Hours>> {
    let Some(h) = h else { return Ok(None) };
    if h.days & 0x7f == 0 {
        bail!("choose at least one day of the week");
    }
    if h.from >= 1440 || h.to >= 1440 || !(-14 * 60..=14 * 60).contains(&h.utc_offset) {
        bail!("those hours are not valid");
    }
    Ok(Some(Hours { days: h.days & 0x7f, ..h }))
}

impl Db {
    // ---- machines ---------------------------------------------------------------------

    /// Register a machine (or, for its owner, re-register it with a fresh token).
    /// Returns the row and the machine token.
    pub fn register_machine(
        &self,
        owner_id: i64,
        endpoint_id: &str,
        name: &str,
        os: &str,
        visibility: Visibility,
    ) -> Result<(MachineRow, String)> {
        let name = clean_name(name)?;
        let token = random_token();
        if let Some(existing) = self.machine_by_endpoint(endpoint_id)? {
            if existing.owner_id != owner_id {
                bail!("this computer is already registered by someone else; they must unregister it first");
            }
            self.with(|c| {
                c.execute(
                    "UPDATE machines SET token_hash = ?2, name = ?3, os = ?4 WHERE id = ?1",
                    params![existing.id, hash_token(&token), name, os],
                )
            })?;
            return Ok((self.machine(existing.id)?.expect("exists"), token));
        }
        self.with(|c| {
            c.execute(
                "INSERT INTO machines (endpoint_id, name, os, owner_id, visibility, token_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![endpoint_id, name, os, owner_id, visibility_str(visibility), hash_token(&token), now()],
            )
        })?;
        Ok((self.machine_by_endpoint(endpoint_id)?.expect("just added"), token))
    }

    pub fn machine(&self, id: i64) -> Result<Option<MachineRow>> {
        self.with(|c| c.query_row("SELECT * FROM machines WHERE id = ?1", [id], MachineRow::from_row).optional())
    }

    pub fn machine_by_endpoint(&self, endpoint_id: &str) -> Result<Option<MachineRow>> {
        self.with(|c| {
            c.query_row("SELECT * FROM machines WHERE endpoint_id = ?1", [endpoint_id], MachineRow::from_row).optional()
        })
    }

    pub fn machine_by_token(&self, token: &str) -> Result<Option<MachineRow>> {
        self.with(|c| {
            c.query_row("SELECT * FROM machines WHERE token_hash = ?1", [hash_token(token)], MachineRow::from_row)
                .optional()
        })
    }

    pub fn machines(&self) -> Result<Vec<MachineRow>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM machines ORDER BY name COLLATE NOCASE")?;
            st.query_map([], MachineRow::from_row)?.collect()
        })
    }

    pub fn rename_machine(&self, id: i64, name: &str) -> Result<()> {
        let name = clean_name(name)?;
        self.with(|c| c.execute("UPDATE machines SET name = ?2 WHERE id = ?1", params![id, name]))?;
        Ok(())
    }

    pub fn set_opens_sessions(&self, id: i64, on: bool) -> Result<()> {
        self.with(|c| c.execute("UPDATE machines SET opens_sessions = ?2 WHERE id = ?1", params![id, on]))?;
        Ok(())
    }

    pub fn set_visibility(&self, id: i64, v: Visibility) -> Result<()> {
        self.with(|c| c.execute("UPDATE machines SET visibility = ?2 WHERE id = ?1", params![id, visibility_str(v)]))?;
        Ok(())
    }

    /// Unregister. The host ID is remembered, so an enrollment key cannot silently bring
    /// it back: it then has to be approved again.
    pub fn remove_machine(&self, id: i64) -> Result<()> {
        self.with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO removed_machines (endpoint_id, removed_at)
                 SELECT endpoint_id, ?2 FROM machines WHERE id = ?1",
                params![id, now()],
            )?;
            c.execute("DELETE FROM machines WHERE id = ?1", [id])
        })?;
        Ok(())
    }

    /// A new token for a machine (the old one stops working).
    pub fn rotate_machine_token(&self, id: i64) -> Result<String> {
        let token = random_token();
        self.with(|c| c.execute("UPDATE machines SET token_hash = ?2 WHERE id = ?1", params![id, hash_token(&token)]))?;
        Ok(token)
    }

    /// What the machine reported about itself.
    pub fn machine_seen(&self, id: i64, addrs: &[String], seen: &rdesk_proto::api::AgentSync) -> Result<()> {
        let (os, in_session, direct) = (seen.os.as_str(), seen.in_session, seen.direct);
        let version: String = seen.version.chars().take(32).collect();
        let addrs: Vec<&str> =
            addrs.iter().map(String::as_str).filter(|a| !a.contains(',') && a.len() < 64).take(16).collect();
        let os: String = os.chars().take(32).collect();
        // Older hosts send none: keep what is known.
        let macs: Vec<String> =
            seen.macs.iter().filter(|m| is_mac(m)).map(|m| m.to_ascii_lowercase()).take(8).collect();
        self.with(|c| {
            c.execute(
                "UPDATE machines SET addrs = ?2, os = ?3, in_session = ?4, last_seen = ?5, direct_access = ?6, \
                 version = ?7, perms_rev = ?8, agents_rev = ?9, agent_cap = ?10 WHERE id = ?1",
                params![
                    id,
                    addrs.join(","),
                    os,
                    in_session,
                    now(),
                    direct,
                    version,
                    seen.perms_rev,
                    seen.agents_rev,
                    seen.agent_cap.map(|p| p.to_text())
                ],
            )?;
            if !macs.is_empty() {
                c.execute("UPDATE machines SET macs = ?2 WHERE id = ?1", params![id, macs.join(",")])?;
            }
            Ok(())
        })?;
        Ok(())
    }

    // ---- sharing ----------------------------------------------------------------------

    /// The people and groups the machine is shared with (users first).
    pub fn shares(&self, machine_id: i64) -> Result<Vec<ShareSpec>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT user_id, group_id, profile_id, until FROM machine_shares WHERE machine_id = ?1
                 ORDER BY group_id IS NOT NULL, COALESCE(user_id, group_id)",
            )?;
            st.query_map([machine_id], |r| {
                let (user, group): (Option<i64>, Option<i64>) = (r.get(0)?, r.get(1)?);
                Ok(ShareSpec {
                    id: user.or(group).unwrap_or_default(),
                    group: group.is_some(),
                    profile: r.get(2)?,
                    until: r.get(3)?,
                })
            })?
            .collect()
        })
    }

    /// Replace the list. Every profile must exist; one person or group appears once (the
    /// last line wins).
    pub fn set_shares(&self, machine_id: i64, lines: &[ShareSpec]) -> Result<()> {
        let profiles = self.profile_map()?;
        let mut seen = HashMap::new();
        for l in lines {
            let Some(p) = profiles.get(&l.profile) else { bail!("no access profile {}", l.profile) };
            seen.insert((l.id, l.group), (*l, ShareRole::closest(p.perms)));
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM machine_shares WHERE machine_id = ?1", [machine_id])?;
        for (l, role) in seen.values() {
            let (user, group) = if l.group { (None, Some(l.id)) } else { (Some(l.id), None) };
            tx.execute(
                "INSERT INTO machine_shares (machine_id, user_id, group_id, role, profile_id, until)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![machine_id, user, group, role.as_str(), l.profile, l.until],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Share the machine with a group (or change how), leaving the other lines as they are.
    pub fn set_group_share(&self, machine_id: i64, group: i64, profile: i64, until: Option<i64>) -> Result<()> {
        let mut lines: Vec<ShareSpec> =
            self.shares(machine_id)?.into_iter().filter(|l| !(l.group && l.id == group)).collect();
        lines.push(ShareSpec { id: group, group: true, profile, until });
        self.set_shares(machine_id, &lines)
    }

    /// Stop sharing the machine with a group. Returns whether it was.
    pub fn remove_group_share(&self, machine_id: i64, group: i64) -> Result<bool> {
        let n = self.with(|c| {
            c.execute("DELETE FROM machine_shares WHERE machine_id = ?1 AND group_id = ?2", params![machine_id, group])
        })?;
        Ok(n > 0)
    }

    pub fn set_everyone_profile(&self, machine_id: i64, profile: i64) -> Result<()> {
        if self.profile(profile)?.is_none() {
            bail!("no access profile {profile}");
        }
        self.with(|c| {
            c.execute("UPDATE machines SET everyone_profile = ?2 WHERE id = ?1", params![machine_id, profile])
        })?;
        Ok(())
    }

    // ---- access profiles ---------------------------------------------------------------

    pub fn profiles(&self) -> Result<Vec<Profile>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM profiles ORDER BY builtin IS NULL, id")?;
            st.query_map([], profile_from_row)?.collect()
        })
    }

    pub fn profile(&self, id: i64) -> Result<Option<Profile>> {
        self.with(|c| c.query_row("SELECT * FROM profiles WHERE id = ?1", [id], profile_from_row).optional())
    }

    fn profile_map(&self) -> Result<HashMap<i64, Profile>> {
        Ok(self.profiles()?.into_iter().map(|p| (p.id, p)).collect())
    }

    pub fn create_profile(&self, p: &SetProfile) -> Result<Profile> {
        let name = clean_name(&p.name)?;
        if p.perms.is_none() {
            bail!("a profile must allow something");
        }
        let hours = clean_hours(p.hours)?;
        let id = self.with(|c| {
            c.execute(
                "INSERT INTO profiles (name, perms, ask, hours, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![name, p.perms.to_text(), p.ask, hours_text(hours), now()],
            )?;
            Ok(c.last_insert_rowid())
        })?;
        Ok(self.profile(id)?.expect("just added"))
    }

    pub fn update_profile(&self, id: i64, p: &SetProfile) -> Result<Profile> {
        let Some(old) = self.profile(id)? else { bail!("no such access profile") };
        if old.builtin.is_some() {
            bail!("the built-in profiles cannot be changed: create another one");
        }
        let name = clean_name(&p.name)?;
        if p.perms.is_none() {
            bail!("a profile must allow something");
        }
        let hours = clean_hours(p.hours)?;
        self.with(|c| {
            c.execute(
                "UPDATE profiles SET name = ?2, perms = ?3, ask = ?4, hours = ?5 WHERE id = ?1",
                params![id, name, p.perms.to_text(), p.ask, hours_text(hours)],
            )
        })?;
        Ok(self.profile(id)?.expect("exists"))
    }

    /// How many shares and computers use the profile (enrollment keys included).
    pub fn profile_uses(&self, id: i64) -> Result<i64> {
        self.with(|c| {
            c.query_row(
                "SELECT (SELECT COUNT(*) FROM machine_shares WHERE profile_id = ?1)
                      + (SELECT COUNT(*) FROM machines WHERE visibility = 'everyone' AND everyone_profile = ?1)
                      + (SELECT COUNT(*) FROM machines WHERE agent_profile = ?1)",
                [id],
                |r| r.get(0),
            )
        })
    }

    pub fn delete_profile(&self, id: i64) -> Result<()> {
        let Some(old) = self.profile(id)? else { bail!("no such access profile") };
        if old.builtin.is_some() {
            bail!("the built-in profiles cannot be deleted");
        }
        let uses = self.profile_uses(id)?;
        if uses > 0 {
            bail!("{uses} share(s) use this profile: give them another one first");
        }
        self.with(|c| {
            c.execute(
                "UPDATE machines SET everyone_profile = ?2 WHERE everyone_profile = ?1",
                params![id, rdesk_proto::api::PROFILE_CONTROL],
            )?;
            c.execute("DELETE FROM profiles WHERE id = ?1", [id])
        })?;
        Ok(())
    }

    /// The machines a profile gives access to (their access changes with it).
    pub fn machines_with_profile(&self, id: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT machine_id FROM machine_shares WHERE profile_id = ?1
                 UNION SELECT id FROM machines WHERE everyone_profile = ?1",
            )?;
            st.query_map([id], |r| r.get(0))?.collect()
        })
    }

    // ---- co-managers ------------------------------------------------------------------

    pub fn managers(&self, machine_id: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT user_id FROM machine_managers WHERE machine_id = ?1 ORDER BY user_id")?;
            st.query_map([machine_id], |r| r.get(0))?.collect()
        })
    }

    pub fn set_managers(&self, machine_id: i64, users: &[i64]) -> Result<()> {
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM machine_managers WHERE machine_id = ?1", [machine_id])?;
        for u in users.iter().collect::<HashSet<_>>() {
            tx.execute("INSERT INTO machine_managers (machine_id, user_id) VALUES (?1, ?2)", params![machine_id, u])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The owner or a co-manager.
    pub fn can_manage(&self, user_id: i64, m: &MachineRow) -> Result<bool> {
        Ok(m.owner_id == user_id || self.managers(m.id)?.contains(&user_id))
    }

    /// What every user may do on `m` right now (users with no access are left out).
    pub fn access_map(&self, m: &MachineRow) -> Result<HashMap<i64, Grant>> {
        self.access_map_at(m, now())
    }

    pub fn access_map_at(&self, m: &MachineRow, t: i64) -> Result<HashMap<i64, Grant>> {
        let mut parts: HashMap<i64, Vec<Grant>> = HashMap::new();
        parts.entry(m.owner_id).or_default().push(Grant::FULL);
        for u in self.managers(m.id)? {
            parts.entry(u).or_default().push(Grant::FULL);
        }
        match m.visibility {
            Visibility::Private => {}
            Visibility::Everyone => {
                let profile = match self.profile(m.everyone_profile)? {
                    Some(p) => p,
                    None => self.profile(rdesk_proto::api::PROFILE_CONTROL)?.expect("built-in profile"),
                };
                let grant = Grant::of_profile(&profile, None, t);
                let all: Vec<i64> = self.with(|c| {
                    let mut st = c.prepare("SELECT id FROM users WHERE disabled = 0")?;
                    st.query_map([], |r| r.get(0))?.collect()
                })?;
                for u in all {
                    parts.entry(u).or_default().push(grant);
                }
            }
            Visibility::Shared => {
                let profiles = self.profile_map()?;
                let rows: Vec<(i64, i64, Option<i64>)> = self.with(|c| {
                    let mut st = c.prepare(
                        "SELECT user_id, profile_id, until FROM machine_shares WHERE machine_id = ?1 AND user_id IS NOT NULL
                         UNION ALL
                         SELECT gm.user_id, s.profile_id, s.until FROM machine_shares s
                         JOIN group_members gm ON gm.group_id = s.group_id WHERE s.machine_id = ?1",
                    )?;
                    st.query_map([m.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect()
                })?;
                for (u, profile, ends) in rows {
                    if let Some(p) = profiles.get(&profile) {
                        parts.entry(u).or_default().push(Grant::of_profile(p, ends, t));
                    }
                }
            }
        }
        Ok(parts.into_iter().map(|(u, g)| (u, Grant::combine(&g))).filter(|(_, g)| !g.is_none()).collect())
    }

    pub fn access_of(&self, user_id: i64, m: &MachineRow) -> Result<Grant> {
        Ok(self.access_map(m)?.get(&user_id).copied().unwrap_or(Grant::NONE))
    }

    pub fn can_access(&self, user_id: i64, m: &MachineRow) -> Result<bool> {
        Ok(!self.access_of(user_id, m)?.is_none())
    }

    /// Who may access the given machines (all of them when `None`), and the agent keys that
    /// cover them, as the users `-key id` ([`crate::agents::COVERED`]): a key that stops
    /// covering a machine is revoked there like a user who lost access.
    pub fn snapshot(&self, machines: Option<&[i64]>) -> Result<Snapshot> {
        let mut out = HashMap::new();
        for m in self.machines()? {
            if machines.is_none_or(|ids| ids.contains(&m.id)) {
                let mut who = self.access_map(&m)?;
                for k in self.agent_keys_covering(m.id)? {
                    who.insert(-k, crate::agents::COVERED);
                }
                out.insert(m.id, who);
            }
        }
        Ok(out)
    }

    /// Record a revocation for everyone whose access in `before` is not fully kept now (lost,
    /// narrowed, or now asking: their tickets carry the old permissions). Returns the
    /// machines with new revocations (to wake their hosts).
    pub fn revoke_lost(&self, before: Snapshot) -> Result<Vec<i64>> {
        let ids: Vec<i64> = before.keys().copied().collect();
        let after = self.snapshot(Some(&ids))?;
        self.revoke_changed(before, &after)
    }

    /// [`Db::revoke_lost`] against a snapshot taken already.
    fn revoke_changed(&self, before: Snapshot, after: &Snapshot) -> Result<Vec<i64>> {
        let t = now();
        let mut touched = Vec::new();
        for (mid, had) in before {
            // Unregistered meanwhile: nothing to revoke there.
            let Some(has) = after.get(&mid) else { continue };
            let lost: Vec<i64> = had
                .iter()
                .filter(|(u, old)| !has.get(u).copied().unwrap_or(Grant::NONE).keeps(**old))
                .map(|(u, _)| *u)
                .collect();
            if lost.is_empty() {
                continue;
            }
            self.with(|c| {
                for u in &lost {
                    c.execute(
                        "INSERT INTO revocations (machine_id, user_id, before) VALUES (?1, ?2, ?3)",
                        params![mid, u, t],
                    )?;
                }
                Ok(())
            })?;
            touched.push(mid);
        }
        Ok(touched)
    }

    /// Shares with an end, or profiles with hours, are in use: access can change with time.
    pub fn has_timed_access(&self) -> Result<bool> {
        self.with(|c| {
            c.query_row(
                "SELECT EXISTS (SELECT 1 FROM machine_shares WHERE until IS NOT NULL)
                     OR EXISTS (SELECT 1 FROM profiles p WHERE p.hours != '' AND
                        (EXISTS (SELECT 1 FROM machine_shares s WHERE s.profile_id = p.id)
                         OR EXISTS (SELECT 1 FROM machines m WHERE m.visibility = 'everyone' AND m.everyone_profile = p.id)))",
                [],
                |r| r.get(0),
            )
        })
    }

    /// Called every little while: revokes what time alone took away since `last` (a share
    /// ended, a profile's hours closed), and drops ended shares. Returns the machines with
    /// new revocations, and what to compare with next time (`None` when access does not
    /// depend on time).
    pub fn timed_tick(&self, last: Option<Snapshot>) -> Result<(Vec<i64>, Option<Snapshot>)> {
        if !self.has_timed_access()? {
            return Ok((Vec::new(), None));
        }
        let now_snap = self.snapshot(None)?;
        let touched = match last {
            Some(before) => self.revoke_changed(before, &now_snap)?,
            None => Vec::new(),
        };
        self.with(|c| c.execute("DELETE FROM machine_shares WHERE until IS NOT NULL AND until <= ?1", [now()]))?;
        Ok((touched, Some(now_snap)))
    }

    /// Void all of a user's tickets everywhere (disabled or removed). Returns the machines.
    pub fn revoke_user(&self, user_id: i64) -> Result<Vec<i64>> {
        let t = now();
        let ids: Vec<i64> = self.machines()?.into_iter().map(|m| m.id).collect();
        self.with(|c| {
            for mid in &ids {
                c.execute(
                    "INSERT INTO revocations (machine_id, user_id, before) VALUES (?1, ?2, ?3)",
                    params![mid, user_id, t],
                )?;
            }
            Ok(())
        })?;
        Ok(ids)
    }

    /// The latest revocation of `user` on `machine`, if any.
    pub fn last_revocation(&self, machine_id: i64, user_id: i64) -> Result<Option<i64>> {
        self.with(|c| {
            c.query_row(
                "SELECT MAX(before) FROM revocations WHERE machine_id = ?1 AND user_id = ?2",
                params![machine_id, user_id],
                |r| r.get(0),
            )
        })
    }

    /// `(cursor, revocations of the last 12 h)` for a machine.
    pub fn revocations(&self, machine_id: i64) -> Result<(i64, Vec<(i64, i64)>)> {
        let since = now() - rdesk_proto::ticket::TICKET_MAX_SECS - rdesk_proto::ticket::CLOCK_SKEW_SECS;
        self.with(|c| {
            c.execute("DELETE FROM revocations WHERE before < ?1", [since])?;
            let cursor: i64 =
                c.query_row("SELECT COALESCE(MAX(id), 0) FROM revocations WHERE machine_id = ?1", [machine_id], |r| {
                    r.get(0)
                })?;
            let mut st = c.prepare(
                "SELECT user_id, MAX(before) FROM revocations WHERE machine_id = ?1 GROUP BY user_id ORDER BY user_id",
            )?;
            let rows = st.query_map([machine_id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
            Ok((cursor, rows))
        })
    }

    // ---- access history ------------------------------------------------------------------

    /// What a host reported: new sessions and ended ones (by session id).
    pub fn record_sessions(&self, machine_id: i64, records: &[AccessRecord]) -> Result<()> {
        let short = |s: &str, n: usize| s.chars().take(n).collect::<String>();
        self.with(|c| {
            for r in records.iter().take(50) {
                c.execute(
                    "INSERT INTO access_log (machine_id, session, user_id, who, client, method, access, started_at, ended_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                     ON CONFLICT (machine_id, session) DO UPDATE SET ended_at = excluded.ended_at",
                    params![
                        machine_id,
                        short(&r.session, 64),
                        r.user_id,
                        short(&r.who, 128),
                        short(&r.client, 128),
                        short(&r.method, 128),
                        short(&r.access, 64),
                        r.started_at,
                        r.ended_at
                    ],
                )?;
            }
            // Keep the last 500 sessions per machine.
            c.execute(
                "DELETE FROM access_log WHERE machine_id = ?1 AND id NOT IN
                 (SELECT id FROM access_log WHERE machine_id = ?1 ORDER BY started_at DESC LIMIT 500)",
                [machine_id],
            )?;
            Ok(())
        })
    }

    pub fn history(&self, machine_id: i64, limit: usize) -> Result<Vec<HistoryEntry>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT who, client, method, access, started_at, ended_at FROM access_log
                 WHERE machine_id = ?1 ORDER BY started_at DESC LIMIT ?2",
            )?;
            st.query_map(params![machine_id, limit as i64], |r| {
                Ok(HistoryEntry {
                    who: r.get(0)?,
                    client: r.get(1)?,
                    method: r.get(2)?,
                    access: r.get(3)?,
                    started_at: r.get(4)?,
                    ended_at: r.get(5)?,
                })
            })?
            .collect()
        })
    }

    // ---- groups -------------------------------------------------------------------------

    pub fn create_group(&self, name: &str, creator: i64) -> Result<i64> {
        let name = clean_name(name)?;
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("INSERT INTO groups (name, created_at) VALUES (?1, ?2)", params![name, now()])?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO group_members (group_id, user_id, role) VALUES (?1, ?2, ?3)",
            params![id, creator, GroupPerms::ALL.to_text()],
        )?;
        tx.commit()?;
        Ok(id)
    }

    pub fn group(&self, id: i64) -> Result<Option<GroupRow>> {
        let name: Option<String> =
            self.with(|c| c.query_row("SELECT name FROM groups WHERE id = ?1", [id], |r| r.get(0)).optional())?;
        let Some(name) = name else { return Ok(None) };
        let members: Vec<(i64, String)> = self.with(|c| {
            let mut st = c.prepare(
                "SELECT gm.user_id, gm.role FROM group_members gm JOIN users u ON u.id = gm.user_id
                 WHERE gm.group_id = ?1 ORDER BY u.email",
            )?;
            st.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        })?;
        Ok(Some(GroupRow { id, name, members: members.into_iter().map(|(u, r)| (u, GroupPerms::parse(&r))).collect() }))
    }

    pub fn groups(&self) -> Result<Vec<GroupRow>> {
        let ids: Vec<i64> = self.with(|c| {
            let mut st = c.prepare("SELECT id FROM groups ORDER BY name COLLATE NOCASE")?;
            st.query_map([], |r| r.get(0))?.collect()
        })?;
        Ok(ids.into_iter().filter_map(|id| self.group(id).ok().flatten()).collect())
    }

    pub fn rename_group(&self, id: i64, name: &str) -> Result<()> {
        let name = clean_name(name)?;
        self.with(|c| c.execute("UPDATE groups SET name = ?2 WHERE id = ?1", params![id, name]))?;
        Ok(())
    }

    pub fn delete_group(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("DELETE FROM groups WHERE id = ?1", [id]))?;
        Ok(())
    }

    /// Add a member, or change what one may do in the group.
    pub fn set_member(&self, group: i64, user: i64, perms: GroupPerms) -> Result<()> {
        if !perms.is_admin() {
            self.ensure_group_admin_left(group, user)?;
        }
        self.with(|c| {
            c.execute(
                "INSERT INTO group_members (group_id, user_id, role) VALUES (?1, ?2, ?3)
                 ON CONFLICT (group_id, user_id) DO UPDATE SET role = excluded.role",
                params![group, user, perms.to_text()],
            )
        })?;
        Ok(())
    }

    pub fn remove_member(&self, group: i64, user: i64) -> Result<()> {
        self.ensure_group_admin_left(group, user)?;
        self.with(|c| {
            c.execute("DELETE FROM group_members WHERE group_id = ?1 AND user_id = ?2", params![group, user])
        })?;
        Ok(())
    }

    /// A group keeps at least one admin (delete the group instead).
    fn ensure_group_admin_left(&self, group: i64, leaving: i64) -> Result<()> {
        let Some(g) = self.group(group)? else { bail!("no such group") };
        let is_admin = g.perms_of(leaving).is_admin();
        let others = g.members.iter().filter(|(u, p)| *u != leaving && p.is_admin()).count();
        if is_admin && others == 0 {
            bail!("a group needs at least one admin: make someone else admin first, or delete the group");
        }
        Ok(())
    }

    /// Machines shared with a group (their access changes with its membership).
    pub fn machines_shared_with_group(&self, group: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT DISTINCT machine_id FROM machine_shares WHERE group_id = ?1")?;
            st.query_map([group], |r| r.get(0))?.collect()
        })
    }
}

pub(crate) fn clean_name(name: &str) -> Result<String> {
    let n: String = name.trim().chars().filter(|c| !c.is_control()).take(64).collect();
    if n.is_empty() {
        bail!("the name cannot be empty");
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn access_rules_and_revocations() {
        let db = Db::memory().unwrap();
        let ana = db.add_user("ana@example.com", true).unwrap().id;
        let bia = db.add_user("bia@example.com", false).unwrap().id;
        let caio = db.add_user("caio@example.com", false).unwrap().id;
        let (m, token) =
            db.register_machine(ana, &"ab".repeat(32), "PC da sala", "windows", Visibility::Private).unwrap();
        assert_eq!(db.machine_by_token(&token).unwrap().unwrap().id, m.id);

        let users = |m: &MachineRow| db.access_map(m).unwrap().keys().copied().collect::<HashSet<_>>();
        // Private: only the owner, even for a system admin who is not the owner.
        assert_eq!(users(&m), HashSet::from([ana]));
        let (m2, _) = db.register_machine(bia, &"cd".repeat(32), "Notebook", "macos", Visibility::Private).unwrap();
        assert!(!db.can_access(ana, &m2).unwrap(), "admins see machines but do not access them");

        // Shared with a user and with a group.
        let fam = db.create_group("Família", caio).unwrap();
        db.set_shares(m.id, &[line(bia, false, ShareRole::View), line(fam, true, ShareRole::Control)]).unwrap();
        assert_eq!(users(&m), HashSet::from([ana]), "shares only count when shared");
        db.set_visibility(m.id, Visibility::Shared).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        assert_eq!(users(&m), HashSet::from([ana, bia, caio]));
        assert_eq!(db.access_of(bia, &m).unwrap().perms, Perms::VIEW);
        assert_eq!(db.access_of(caio, &m).unwrap(), Grant::FULL);

        // Caio leaves the group → loses access → revocation.
        db.set_member(fam, bia, GroupPerms::ALL).unwrap();
        db.set_member(fam, ana, GroupPerms::ALL).unwrap();
        let before = db.snapshot(Some(&db.machines_shared_with_group(fam).unwrap())).unwrap();
        db.remove_member(fam, caio).unwrap();
        assert_eq!(db.revoke_lost(before).unwrap(), vec![m.id]);
        let (cursor, revs) = db.revocations(m.id).unwrap();
        assert!(cursor > 0);
        assert_eq!(revs.iter().map(|r| r.0).collect::<Vec<_>>(), vec![caio]);

        // Narrowing access revokes too (Bia: full control through the group → view only).
        let before = db.snapshot(Some(&[m.id])).unwrap();
        db.remove_member(fam, bia).unwrap();
        assert_eq!(db.revoke_lost(before).unwrap(), vec![m.id]);
        assert_eq!(db.access_of(bia, &m).unwrap().perms, Perms::VIEW);
        // A co-manager has full access and may manage.
        db.set_managers(m.id, &[bia]).unwrap();
        assert_eq!(db.access_of(bia, &m).unwrap(), Grant::FULL);
        assert!(db.can_manage(bia, &m).unwrap() && !db.can_manage(caio, &m).unwrap());
        db.set_managers(m.id, &[]).unwrap();

        // Everyone: all enabled users.
        db.set_visibility(m.id, Visibility::Everyone).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        assert_eq!(users(&m), HashSet::from([ana, bia, caio]));

        // Someone else cannot take a registered machine over.
        assert!(db.register_machine(bia, &"ab".repeat(32), "x", "", Visibility::Private).is_err());
        // The owner can re-register it (new token).
        let (_, t2) = db.register_machine(ana, &"ab".repeat(32), "PC", "windows", Visibility::Private).unwrap();
        assert!(db.machine_by_token(&token).unwrap().is_none());
        assert!(db.machine_by_token(&t2).unwrap().is_some());
    }

    #[test]
    fn groups_keep_an_admin() {
        let db = Db::memory().unwrap();
        let a = db.add_user("a@example.com", false).unwrap().id;
        let b = db.add_user("b@example.com", false).unwrap().id;
        let g = db.create_group("G", a).unwrap();
        db.set_member(g, b, GroupPerms::NONE).unwrap();
        assert!(db.remove_member(g, a).is_err(), "last admin cannot leave");
        assert!(db.set_member(g, a, GroupPerms::PEOPLE).is_err(), "nor lose any permission");
        db.set_member(g, b, GroupPerms::ALL).unwrap();
        db.remove_member(g, a).unwrap();
        assert_eq!(db.group(g).unwrap().unwrap().members, vec![(b, GroupPerms::ALL)]);
        // Stored as the old roles where they fit, so older servers read them.
        db.set_member(g, a, GroupPerms::COMPUTERS).unwrap();
        assert_eq!(db.group(g).unwrap().unwrap().perms_of(a), GroupPerms::COMPUTERS);
    }

    #[test]
    fn profiles_hours_ends_and_asking() {
        use rdesk_proto::Perm;
        let db = Db::memory().unwrap();
        let ana = db.add_user("ana@example.com", false).unwrap().id;
        let bia = db.add_user("bia@example.com", false).unwrap().id;
        let (m, _) = db.register_machine(ana, &"ab".repeat(32), "PC", "windows", Visibility::Shared).unwrap();
        // The built-in profiles are there, and cannot change.
        assert_eq!(db.profiles().unwrap().len(), 4);
        let set = |name: &str, perms: Perms, ask: bool, hours: Option<Hours>| SetProfile {
            name: name.into(),
            perms,
            ask,
            hours,
        };
        assert!(db.update_profile(1, &set("x", Perms::VIEW, false, None)).is_err());
        assert!(db.delete_profile(1).is_err());

        // Support: see and control, no files, asking first.
        let support = Perms::of(&[Perm::Screen, Perm::Input, Perm::Clipboard]);
        let p = db.create_profile(&set("Suporte", support, true, None)).unwrap();
        db.set_shares(m.id, &[ShareSpec { id: bia, group: false, profile: p.id, until: None }]).unwrap();
        let g = db.access_of(bia, &db.machine(m.id).unwrap().unwrap()).unwrap();
        assert_eq!((g.perms, g.ask), (support, true));
        // With view only besides (no asking), asking still covers the rest.
        assert_eq!(
            Grant::combine(&[g, Grant { perms: Perms::VIEW, ask: false, until: None }]),
            Grant { perms: support.union(Perms::VIEW), ask: true, until: None }
        );
        // Free control besides: nothing to ask.
        assert!(!Grant::combine(&[g, Grant::FULL]).ask);
        // An owner's tickets do not end with a group's share of the same computer.
        let timed = Grant { perms: Perms::VIEW, ask: false, until: Some(5) };
        assert_eq!(Grant::combine(&[Grant::FULL, timed]).until, None);
        assert_eq!(Grant::combine(&[Grant { perms: Perms::FILES, ..Grant::FULL }, timed]).until, Some(5));
        // Turning asking on counts as narrowing.
        assert!(!g.keeps(Grant { ask: false, ..g }));
        assert!(Grant { ask: false, ..g }.keeps(g));
        // A profile in use cannot be deleted.
        assert!(db.delete_profile(p.id).is_err());

        // Older hosts: they cannot ask (nothing), and get the coarse access that fits.
        assert_eq!(g.on_host(0), (Perms::NONE, true));
        let free = Grant { ask: false, ..g };
        assert_eq!(free.on_host(0).0, Perms::of(&[Perm::Input, Perm::Clipboard]));
        assert_eq!(free.on_host(rdesk_proto::api::PERMS_REV), (support, false));
        assert_eq!(Grant::FULL.on_host(0), (Perms::ALL, false));

        // Hours: Mondays 09:00–18:00 in UTC-3. 2024-01-01 was a Monday.
        let monday = 1_704_067_200; // 2024-01-01 00:00 UTC
        let hours = Hours { days: 1, from: 9 * 60, to: 18 * 60, utc_offset: -180 };
        let office = db.create_profile(&set("Escritório", Perms::VIEW, false, Some(hours))).unwrap();
        db.set_shares(m.id, &[ShareSpec { id: bia, group: false, profile: office.id, until: None }]).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        let at = |h: i64| db.access_map_at(&m, monday + h * 3600).unwrap().get(&bia).copied().unwrap_or_default();
        assert!(at(11).is_none(), "08:00 there");
        assert_eq!(at(12).perms, Perms::VIEW, "09:00 there");
        assert_eq!(at(12).until, Some(monday + 21 * 3600), "until 18:00 there");
        assert!(at(21).is_none(), "18:00 there");
        assert!(at(24 + 12).is_none(), "Tuesday");

        // A share that ends.
        let t = now();
        db.set_shares(m.id, &[ShareSpec { id: bia, group: false, profile: 2, until: Some(t + 3600) }]).unwrap();
        assert_eq!(db.access_of(bia, &m).unwrap().until, Some(t + 3600));
        assert!(!db.access_map_at(&m, t + 3600).unwrap().contains_key(&bia));

        // Time alone takes it away: the tick revokes it and drops the share.
        let (_, last) = db.timed_tick(None).unwrap();
        let mut last = last.expect("access depends on time");
        last.get_mut(&m.id).unwrap().insert(bia, Grant::FULL);
        db.with(|c| c.execute("UPDATE machine_shares SET until = ?1", [t - 1])).unwrap();
        let (touched, _) = db.timed_tick(Some(last)).unwrap();
        assert_eq!(touched, vec![m.id]);
        assert!(db.shares(m.id).unwrap().is_empty());
        assert!(!db.has_timed_access().unwrap());
    }
}

#[cfg(test)]
fn line(id: i64, group: bool, role: ShareRole) -> ShareSpec {
    ShareSpec { id, group, profile: role.profile(), until: None }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn sessions_are_recorded_and_closed() {
        let db = Db::memory().unwrap();
        let ana = db.add_user("ana@example.com", false).unwrap().id;
        let (m, _) = db.register_machine(ana, &"ab".repeat(32), "PC", "", Visibility::Private).unwrap();
        let mut r = AccessRecord {
            session: "s1".into(),
            user_id: Some(ana),
            who: "ana@example.com".into(),
            client: "laptop".into(),
            method: "server ticket".into(),
            access: "screen,input,files".into(),
            started_at: 100,
            ended_at: None,
        };
        db.record_sessions(m.id, &[r.clone()]).unwrap();
        r.ended_at = Some(160);
        db.record_sessions(m.id, &[r]).unwrap();
        let h = db.history(m.id, 10).unwrap();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].ended_at, Some(160));
    }
}
