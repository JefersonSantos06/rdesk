//! AI agents (MCP): agent keys, and what an agent may do on a computer.
//!
//! * **Off by default, computer by computer.** Who manages a computer chooses the access
//!   profile agents get there ([`MachineRow::agent_profile`], 0: off). Its host must also
//!   accept agents in its own settings, and refuses them otherwise, whatever this server
//!   says.
//! * **Agent keys.** A user creates one in the app: a name, the computers it may reach (ones
//!   they may reach themselves) and groups it covers (ones they are a member of), an expiry.
//!   The secret is shown once; only its hash is kept. `rdesk mcp` presents it as its bearer
//!   token here and as its relay token. Its computers and groups can be changed later.
//! * **Groups.** A key reaches every computer shared with one of its groups, worked out at
//!   each request, for as long as its owner is a member: a computer shared with the group
//!   later counts without editing the key.
//! * **Least privilege.** On a computer an agent gets what its user may do there, narrowed
//!   by the computer's agent profile and by [`Perms::AGENT_MAX`] (never the clipboard, sound,
//!   restarting, locking, the black screen or blocking the keyboard there). Its tickets
//!   last at most an hour and are marked as an agent's, so the host shows and logs it as
//!   one, and hosts from before agents refuse them.
//! * **Revocation.** Revoking a key, or changing a computer's agent profile, records a
//!   revocation under `-key id` ([`AgentMark::revocation_id`]): the hosts end the agent's
//!   sessions. Its user losing access ends them too (the ticket carries the user's id). A
//!   computer the key stops covering (taken off its list, its group unbound, unshared from
//!   the group, its owner leaving the group) ends them there: access snapshots
//!   ([`Db::snapshot`]) list each covering key as the user `-key id` ([`COVERED`]), so every
//!   change already followed by [`Db::revoke_lost`] revokes the key where it lost the
//!   computer.
//! * **Audit.** Keys made and revoked, every ticket, and the actions the agent reports go
//!   to the audit log as "agent <name> of <user>"; the host logs what it does as well.

use anyhow::{Result, bail};
use axum::Json;
use axum::extract::{Path, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use base64::Engine as _;
use rdesk_proto::Perms;
use rdesk_proto::api::{
    AGENT_KEY_MAX_DAYS, AGENT_TICKET_SECS, AGENTS_REV, AgentComputer, AgentKey, AgentLog, AgentWho, CreatedAgentKey,
    EditAgentKey, GroupRef, MachineRef, NewAgentKey, TicketRequest, TicketResponse, UserRef, agent_key_text,
    parse_agent_key,
};
use rdesk_proto::ticket::{AgentMark, SignedTicket, TicketClaims};
use rusqlite::{OptionalExtension, params};

use crate::access::{Grant, MachineRow, clean_name};
use crate::api::{Authed, Error};
use crate::db::{Db, User, hash_token, now, random_token};
use crate::machines::{parse_endpoint, view};
use crate::state::Shared;

#[derive(Debug, Clone, PartialEq)]
pub struct AgentKeyRow {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub prefix: String,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used: Option<i64>,
    pub revoked: bool,
}

impl AgentKeyRow {
    fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get("id")?,
            user_id: r.get("user_id")?,
            name: r.get("name")?,
            prefix: r.get("prefix")?,
            created_at: r.get("created_at")?,
            expires_at: r.get("expires_at")?,
            last_used: r.get("last_used")?,
            revoked: r.get("revoked")?,
        })
    }

    pub fn usable(&self) -> bool {
        !self.revoked && self.expires_at > now()
    }

    pub fn mark(&self) -> AgentMark {
        AgentMark { id: self.id, name: self.name.clone() }
    }
}

/// How an access snapshot lists a key that covers a computer (as the user `-key id`): losing
/// it there revokes the key's tickets there.
pub const COVERED: Grant = Grant { perms: Perms::AGENT_MAX, ask: false, until: None };

/// The secret part of a key's text (the whole text when it is only the secret).
fn secret_of(key: &str) -> String {
    parse_agent_key(key).map(|(_, s)| s).unwrap_or_else(|| key.trim().to_string())
}

impl Db {
    /// A new key for `machines` and `groups`; returns it and its secret (only its hash is
    /// stored).
    pub fn create_agent_key(
        &self,
        user_id: i64,
        name: &str,
        machines: &[i64],
        groups: &[i64],
        days: u32,
    ) -> Result<(AgentKeyRow, String)> {
        let name = clean_name(name)?;
        if !(1..=AGENT_KEY_MAX_DAYS).contains(&days) {
            bail!("a key lasts from 1 to {AGENT_KEY_MAX_DAYS} days");
        }
        if machines.is_empty() && groups.is_empty() {
            bail!("choose the computers or groups this agent may reach");
        }
        let secret = random_token();
        let prefix: String = secret.chars().take(6).collect();
        let t = now();
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO agent_keys (user_id, name, key_hash, prefix, created_at, expires_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![user_id, name, hash_token(&secret), prefix, t, t + i64::from(days) * 86_400],
        )?;
        let id = tx.last_insert_rowid();
        for m in machines {
            tx.execute(
                "INSERT OR IGNORE INTO agent_key_machines (key_id, machine_id) VALUES (?1, ?2)",
                params![id, m],
            )?;
        }
        for g in groups {
            tx.execute("INSERT OR IGNORE INTO agent_key_groups (key_id, group_id) VALUES (?1, ?2)", params![id, g])?;
        }
        tx.commit()?;
        drop(conn);
        Ok((self.agent_key(id)?.expect("just added"), secret))
    }

    /// Replace a key's computers and groups (its secret, name and expiry stay). The caller
    /// revokes where it no longer reaches ([`Db::snapshot`] before, [`Db::revoke_lost`] after).
    pub fn set_agent_key_scope(&self, key_id: i64, machines: &[i64], groups: &[i64]) -> Result<()> {
        if machines.is_empty() && groups.is_empty() {
            bail!("choose the computers or groups this agent may reach");
        }
        let mut conn = self.0.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM agent_key_machines WHERE key_id = ?1", [key_id])?;
        tx.execute("DELETE FROM agent_key_groups WHERE key_id = ?1", [key_id])?;
        for m in machines {
            tx.execute(
                "INSERT OR IGNORE INTO agent_key_machines (key_id, machine_id) VALUES (?1, ?2)",
                params![key_id, m],
            )?;
        }
        for g in groups {
            tx.execute(
                "INSERT OR IGNORE INTO agent_key_groups (key_id, group_id) VALUES (?1, ?2)",
                params![key_id, g],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The groups a key covers (whether or not its owner is still a member).
    pub fn agent_key_groups(&self, key_id: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT group_id FROM agent_key_groups WHERE key_id = ?1 ORDER BY group_id")?;
            st.query_map([key_id], |r| r.get(0))?.collect()
        })
    }

    /// Every computer a key covers now: those chosen one by one, and those shared with its
    /// groups that its owner is a member of.
    pub fn agent_key_covers(&self, key_id: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT machine_id FROM agent_key_machines WHERE key_id = ?1
                 UNION
                 SELECT s.machine_id FROM agent_key_groups kg
                   JOIN agent_keys k ON k.id = kg.key_id
                   JOIN group_members gm ON gm.group_id = kg.group_id AND gm.user_id = k.user_id
                   JOIN machine_shares s ON s.group_id = kg.group_id
                  WHERE kg.key_id = ?1
                 ORDER BY 1",
            )?;
            st.query_map([key_id], |r| r.get(0))?.collect()
        })
    }

    /// The keys (not revoked) that cover `machine` now, one by one or through a group.
    pub fn agent_keys_covering(&self, machine: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare(
                "SELECT a.key_id FROM agent_key_machines a JOIN agent_keys k ON k.id = a.key_id
                  WHERE a.machine_id = ?1 AND k.revoked = 0
                 UNION
                 SELECT kg.key_id FROM machine_shares s
                   JOIN agent_key_groups kg ON kg.group_id = s.group_id
                   JOIN agent_keys k ON k.id = kg.key_id AND k.revoked = 0
                   JOIN group_members gm ON gm.group_id = kg.group_id AND gm.user_id = k.user_id
                  WHERE s.machine_id = ?1",
            )?;
            st.query_map([machine], |r| r.get(0))?.collect()
        })
    }

    pub fn agent_key(&self, id: i64) -> Result<Option<AgentKeyRow>> {
        self.with(|c| c.query_row("SELECT * FROM agent_keys WHERE id = ?1", [id], AgentKeyRow::from_row).optional())
    }

    /// The key a bearer token stands for (its full text or just its secret).
    pub fn agent_key_by_token(&self, token: &str) -> Result<Option<AgentKeyRow>> {
        let hash = hash_token(&secret_of(token));
        self.with(|c| {
            c.query_row("SELECT * FROM agent_keys WHERE key_hash = ?1", [hash], AgentKeyRow::from_row).optional()
        })
    }

    /// A usable key whose user is still allowed in (the relay lets it in).
    pub fn agent_token_ok(&self, token: &str) -> bool {
        matches!(self.agent_key_by_token(token), Ok(Some(k)) if k.usable()
            && matches!(self.user(k.user_id), Ok(Some(u)) if !u.disabled))
    }

    pub fn agent_keys(&self, user_id: i64) -> Result<Vec<AgentKeyRow>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT * FROM agent_keys WHERE user_id = ?1 ORDER BY created_at DESC, id DESC")?;
            st.query_map([user_id], AgentKeyRow::from_row)?.collect()
        })
    }

    pub fn agent_key_machines(&self, key_id: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st =
                c.prepare("SELECT machine_id FROM agent_key_machines WHERE key_id = ?1 ORDER BY machine_id")?;
            st.query_map([key_id], |r| r.get(0))?.collect()
        })
    }

    fn touch_agent_key(&self, id: i64) -> Result<()> {
        self.with(|c| c.execute("UPDATE agent_keys SET last_used = ?2 WHERE id = ?1", params![id, now()]))?;
        Ok(())
    }

    /// Void the key's tickets on `machines` (its sessions there end). Returns them.
    fn revoke_agent_on(&self, key_id: i64, machines: &[i64]) -> Result<Vec<i64>> {
        let t = now();
        self.with(|c| {
            for m in machines {
                c.execute(
                    "INSERT INTO revocations (machine_id, user_id, before) VALUES (?1, ?2, ?3)",
                    params![m, -key_id, t],
                )?;
            }
            Ok(())
        })?;
        Ok(machines.to_vec())
    }

    /// Revoke a key: it stops working, and its sessions end. Returns the machines to wake.
    pub fn revoke_agent_key(&self, id: i64) -> Result<Vec<i64>> {
        let machines = self.agent_key_covers(id)?;
        self.with(|c| c.execute("UPDATE agent_keys SET revoked = 1 WHERE id = ?1", [id]))?;
        self.revoke_agent_on(id, &machines)
    }

    /// End every agent's sessions on `machine` (its agent access changed).
    pub fn revoke_agents_on(&self, machine: i64) -> Result<()> {
        for k in self.agent_keys_covering(machine)? {
            self.revoke_agent_on(k, &[machine])?;
        }
        Ok(())
    }

    /// Turn agents off on a computer (0) or give them a profile there.
    pub fn set_agent_profile(&self, machine: i64, profile: i64) -> Result<()> {
        if profile != 0 && self.profile(profile)?.is_none() {
            bail!("no access profile {profile}");
        }
        self.with(|c| c.execute("UPDATE machines SET agent_profile = ?2 WHERE id = ?1", params![machine, profile]))?;
        self.revoke_agents_on(machine)
    }

    /// The machines whose agent profile is `profile` (its agents' access changes with it).
    pub fn machines_with_agent_profile(&self, profile: i64) -> Result<Vec<i64>> {
        self.with(|c| {
            let mut st = c.prepare("SELECT id FROM machines WHERE agent_profile = ?1")?;
            st.query_map([profile], |r| r.get(0))?.collect()
        })
    }

    /// What `key`'s agent may do on `m` now, or why nothing.
    pub fn agent_grant(&self, key: &AgentKeyRow, user: &User, m: &MachineRow) -> Result<Result<Grant, String>> {
        if !key.usable() {
            return Ok(Err("this agent key expired or was revoked".into()));
        }
        if !user.can_connect || user.disabled {
            return Ok(Err(format!("{} (an administrator turned it off)", rdesk_proto::api::NO_CONNECT_ACCOUNT)));
        }
        if !self.agent_key_covers(key.id)?.contains(&m.id) {
            return Ok(Err("this agent key is not for this computer".into()));
        }
        if m.agent_profile == 0 {
            return Ok(Err("AI agents are off for this computer (whoever manages it can turn them on)".into()));
        }
        let Some(profile) = self.profile(m.agent_profile)? else {
            return Ok(Err("AI agents are off for this computer (its agent profile no longer exists)".into()));
        };
        let mine = self.access_of(user.id, m)?;
        if mine.is_none() {
            return Ok(Err("the agent key's owner does not have access to this computer".into()));
        }
        let given = Grant::of_profile(&profile, None, now());
        let mut perms = mine.perms.intersect(given.perms).intersect(Perms::AGENT_MAX);
        if m.agents_rev < AGENTS_REV {
            return Ok(Err("the rdesk this computer runs does not know AI agents: it must be updated".into()));
        }
        let Some(cap) = m.agent_cap else {
            return Ok(Err(
                "this computer does not accept AI agents: turn them on there (This computer → Security), or from \
                 the app (Settings → AI agents → Turn on there)"
                    .into(),
            ));
        };
        perms = perms.intersect(cap);
        if perms.is_none() {
            return Ok(Err("nothing is left for AI agents on this computer (its settings and profiles)".into()));
        }
        let until = [mine.until, given.until].into_iter().flatten().min();
        Ok(Ok(Grant { perms, ask: mine.ask || given.ask, until }))
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> Error {
    Error(code, msg.into())
}

fn user_ref(u: &User) -> UserRef {
    UserRef { id: u.id, email: u.email.clone(), name: u.name.clone() }
}

/// "agent CI of ana@example.com", for the audit log.
fn agent_label(k: &AgentKeyRow, u: &User) -> String {
    format!("agent {} of {}", k.name, u.email)
}

/// An agent key presented as the bearer token, still usable, with its user.
pub struct AgentAuth {
    pub key: AgentKeyRow,
    pub user: User,
}

impl axum::extract::FromRequestParts<Shared> for AgentAuth {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, st: &Shared) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .ok_or_else(|| err(StatusCode::UNAUTHORIZED, "no agent key"))?;
        let bad = || err(StatusCode::UNAUTHORIZED, "this agent key is not valid (unknown, expired or revoked)");
        let key = st.db.agent_key_by_token(token)?.filter(AgentKeyRow::usable).ok_or_else(bad)?;
        let user = st.db.user(key.user_id)?.filter(|u| !u.disabled).ok_or_else(bad)?;
        st.db.touch_agent_key(key.id)?;
        Ok(Self { key, user })
    }
}

fn key_view(st: &Shared, k: &AgentKeyRow) -> Result<AgentKey, Error> {
    let chosen = st.db.agent_key_machines(k.id)?;
    let mut machines = Vec::new();
    let mut via_groups = Vec::new();
    for id in st.db.agent_key_covers(k.id)? {
        if let Some(m) = st.db.machine(id)? {
            let r = MachineRef { id, name: m.name };
            if chosen.contains(&id) { machines.push(r) } else { via_groups.push(r) }
        }
    }
    let mut groups = Vec::new();
    for id in st.db.agent_key_groups(k.id)? {
        if let Some(g) = st.db.group(id)? {
            groups.push(GroupRef { id, name: g.name });
        }
    }
    Ok(AgentKey {
        id: k.id,
        name: k.name.clone(),
        prefix: k.prefix.clone(),
        machines,
        created_at: k.created_at,
        expires_at: k.expires_at,
        last_used: k.last_used,
        revoked: k.revoked,
        groups,
        via_groups,
        editable: true,
    })
}

/// The computers and groups a user may put on a key: computers they may reach, groups they
/// are a member of. Returns their names, for the audit log.
fn check_scope(st: &Shared, user: &User, machines: &[i64], groups: &[i64]) -> Result<Vec<String>, Error> {
    if !user.can_connect {
        return Err(err(
            StatusCode::FORBIDDEN,
            format!("{} (an administrator turned it off)", rdesk_proto::api::NO_CONNECT_ACCOUNT),
        ));
    }
    if machines.is_empty() && groups.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "choose the computers or groups this agent may reach"));
    }
    let mut names = Vec::new();
    for id in machines {
        let m = st.db.machine(*id)?.ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("no computer {id}")))?;
        if !st.db.can_access(user.id, &m)? {
            return Err(err(StatusCode::FORBIDDEN, format!("you do not have access to {}", m.name)));
        }
        names.push(m.name);
    }
    for id in groups {
        let g = st.db.group(*id)?.ok_or_else(|| err(StatusCode::BAD_REQUEST, format!("no group {id}")))?;
        if !g.is_member(user.id) {
            return Err(err(StatusCode::FORBIDDEN, format!("you are not a member of the group {}", g.name)));
        }
        names.push(format!("group {}", g.name));
    }
    Ok(names)
}

/// `GET /api/agent-keys`: the user's own keys.
pub async fn list_keys(State(st): State<Shared>, Authed(s): Authed) -> Result<Json<Vec<AgentKey>>, Error> {
    let keys = st.db.agent_keys(s.user.id)?;
    Ok(Json(keys.iter().map(|k| key_view(&st, k)).collect::<Result<_, _>>()?))
}

/// `POST /api/agent-keys`: the key's text is in the answer, and only there.
pub async fn create_key(
    State(st): State<Shared>,
    Authed(s): Authed,
    Json(req): Json<NewAgentKey>,
) -> Result<Json<CreatedAgentKey>, Error> {
    let names = check_scope(&st, &s.user, &req.machines, &req.groups)?.join(", ");
    let (k, secret) = st
        .db
        .create_agent_key(s.user.id, &req.name, &req.machines, &req.groups, req.expires_in_days)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    st.db.audit(Some(s.user.id), "agent-key-created", &format!("{} ({}…) for {names}", k.name, k.prefix));
    let key = agent_key_text(st.public.as_str(), &secret);
    Ok(Json(CreatedAgentKey { key, info: key_view(&st, &k)? }))
}

/// `DELETE /api/agent-keys/{id}`: revoke one of one's keys (its sessions end).
pub async fn revoke_key(State(st): State<Shared>, Authed(s): Authed, Path(id): Path<i64>) -> Result<StatusCode, Error> {
    let k = st.db.agent_key(id)?.filter(|k| k.user_id == s.user.id);
    let k = k.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such key"))?;
    let touched = st.db.revoke_agent_key(k.id)?;
    st.wake(&touched);
    st.db.audit(Some(s.user.id), "agent-key-revoked", &k.name);
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/agent-keys/{id}`: change one of one's keys' computers and groups (same secret).
/// Where it no longer reaches, its sessions end.
pub async fn update_key(
    State(st): State<Shared>,
    Authed(s): Authed,
    Path(id): Path<i64>,
    Json(req): Json<EditAgentKey>,
) -> Result<Json<AgentKey>, Error> {
    let k = st.db.agent_key(id)?.filter(|k| k.user_id == s.user.id);
    let k = k.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such key"))?;
    if !k.usable() {
        return Err(err(StatusCode::BAD_REQUEST, "this agent key expired or was revoked"));
    }
    // A group stays only while its owner is a member (it would not count otherwise).
    let names = check_scope(&st, &s.user, &req.machines, &req.groups)?.join(", ");
    let before = st.db.snapshot(Some(&st.db.agent_key_covers(k.id)?))?;
    st.db
        .set_agent_key_scope(k.id, &req.machines, &req.groups)
        .map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    let touched = st.db.revoke_lost(before)?;
    st.wake(&touched);
    st.db.audit(Some(s.user.id), "agent-key-changed", &format!("{} ({}…) for {names}", k.name, k.prefix));
    Ok(Json(key_view(&st, &k)?))
}

/// `GET /api/mcp/me`.
pub async fn me(State(st): State<Shared>, a: AgentAuth) -> Result<Json<AgentWho>, Error> {
    Ok(Json(AgentWho {
        key_id: a.key.id,
        key_name: a.key.name.clone(),
        user: user_ref(&a.user),
        server_name: st.cfg.name.clone(),
        relay_url: st.relay_url(),
        expires_at: a.key.expires_at,
    }))
}

fn online(st: &Shared, m: &MachineRow) -> bool {
    parse_endpoint(&m.endpoint_id)
        .ok()
        .and_then(|b| iroh_base::EndpointId::from_bytes(&b).ok())
        .is_some_and(|id| st.online.contains(&id))
}

/// `GET /api/mcp/machines`: the key's computers, with what the agent may do on each now.
pub async fn machines(State(st): State<Shared>, a: AgentAuth) -> Result<Json<Vec<AgentComputer>>, Error> {
    let mut out = Vec::new();
    for id in st.db.agent_key_covers(a.key.id)? {
        let Some(m) = st.db.machine(id)? else { continue };
        let (perms, ask, blocked) = match st.db.agent_grant(&a.key, &a.user, &m)? {
            Ok(g) => (g.perms, g.ask, None),
            Err(why) => (Perms::NONE, false, Some(why)),
        };
        let on = online(&st, &m);
        out.push(AgentComputer {
            id: m.id,
            name: m.name.clone(),
            os: m.os.clone(),
            endpoint_id: m.endpoint_id.clone(),
            addrs: m.addrs.clone(),
            online: on,
            in_session: on && m.in_session,
            perms,
            ask,
            blocked,
        });
    }
    Ok(Json(out))
}

/// `POST /api/mcp/machines/{id}/ticket`: an agent's ticket, for one client endpoint.
pub async fn ticket(
    State(st): State<Shared>,
    a: AgentAuth,
    Path(id): Path<i64>,
    Json(req): Json<TicketRequest>,
) -> Result<Json<TicketResponse>, Error> {
    let m = st.db.machine(id)?.ok_or_else(|| err(StatusCode::NOT_FOUND, "no such computer"))?;
    let grant = match st.db.agent_grant(&a.key, &a.user, &m)? {
        Ok(g) => g,
        Err(why) => {
            st.db.audit(
                Some(a.user.id),
                "agent-ticket-refused",
                &format!("{}: {} ({why})", agent_label(&a.key, &a.user), m.name),
            );
            return Err(err(StatusCode::FORBIDDEN, why));
        }
    };
    let client = parse_endpoint(&req.client)?;
    let machine = parse_endpoint(&m.endpoint_id)?;
    // Newer than any revocation of its user or its key there (second resolution).
    let mark = a.key.mark();
    let last = [st.db.last_revocation(m.id, a.user.id)?, st.db.last_revocation(m.id, mark.revocation_id())?];
    let t = last.into_iter().flatten().map(|r| r + 1).fold(now(), i64::max);
    let mut ticket_id = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut ticket_id);
    let ends = (t + AGENT_TICKET_SECS).min(a.key.expires_at);
    let claims = TicketClaims {
        ticket_id,
        machine,
        client,
        user_id: a.user.id,
        user_email: a.user.email.clone(),
        user_name: a.user.name.clone(),
        role: grant.perms.agent_ticket_text(grant.ask, &mark),
        issued_at: t,
        expires_at: grant.until.map_or(ends, |u| u.min(ends)),
    };
    let bytes = claims.to_bytes();
    let sig = st.key.sign(&SignedTicket::signed_message(&bytes));
    st.db.audit(
        Some(a.user.id),
        "agent-ticket",
        &format!("{}: {} ({})", agent_label(&a.key, &a.user), m.name, grant.perms.label()),
    );
    let signed = SignedTicket { claims: bytes, signature: sig.to_bytes() };
    Ok(Json(TicketResponse {
        ticket: base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signed.to_bytes()),
        expires_at: claims.expires_at,
        machine: view(&st, &m, Some(a.user.id))?,
    }))
}

/// `POST /api/mcp/log`: an action the agent took, for the audit log (the host logs what
/// it sees as well).
pub async fn log(State(st): State<Shared>, a: AgentAuth, Json(req): Json<AgentLog>) -> Result<StatusCode, Error> {
    if !st.db.agent_key_covers(a.key.id)?.contains(&req.machine) {
        return Err(err(StatusCode::FORBIDDEN, "this agent key is not for this computer"));
    }
    let name = st.db.machine(req.machine)?.map(|m| m.name).unwrap_or_default();
    let action: String = req.action.chars().filter(|c| !c.is_control()).take(500).collect();
    st.db.audit(Some(a.user.id), "agent-action", &format!("{}: {name}: {action}", agent_label(&a.key, &a.user)));
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdesk_proto::Perm;
    use rdesk_proto::api::{PROFILE_CONTROL, Visibility};

    #[test]
    fn grants_need_both_sides_and_stay_narrow() {
        let db = Db::memory().unwrap();
        let ana = db.add_user("ana@example.com", false).unwrap();
        let (m, _) = db.register_machine(ana.id, &hex::encode([1u8; 32]), "VM", "linux", Visibility::Private).unwrap();
        let (k, secret) = db.create_agent_key(ana.id, "CI", &[m.id], &[], 30).unwrap();
        assert_eq!(db.agent_key_by_token(&agent_key_text("https://x", &secret)).unwrap().unwrap().id, k.id);
        assert!(db.agent_token_ok(&secret));

        // Off on the server, by default.
        let m = db.machine(m.id).unwrap().unwrap();
        assert!(db.agent_grant(&k, &ana, &m).unwrap().unwrap_err().contains("off"));
        db.set_agent_profile(m.id, PROFILE_CONTROL).unwrap();
        // An older host, then one that refuses agents.
        let m = db.machine(m.id).unwrap().unwrap();
        assert!(db.agent_grant(&k, &ana, &m).unwrap().unwrap_err().contains("updated"));
        let seen = |cap: Option<Perms>| rdesk_proto::api::AgentSync {
            cursor: 0,
            addrs: vec![],
            os: "linux".into(),
            version: "1".into(),
            in_session: false,
            sessions: vec![],
            server_key: String::new(),
            direct: false,
            update_seen: String::new(),
            macs: vec![],
            perms_rev: 1,
            agents_rev: AGENTS_REV,
            agent_cap: cap,
        };
        db.machine_seen(m.id, &[], &seen(None)).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        assert!(db.agent_grant(&k, &ana, &m).unwrap().unwrap_err().contains("does not accept"));
        // Both on: never more than agents may have, nor than the host allows.
        db.machine_seen(m.id, &[], &seen(Some(Perms::AGENT_MAX.without(Perm::Tunnel)))).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        let g = db.agent_grant(&k, &ana, &m).unwrap().unwrap();
        assert_eq!(g.perms, Perms::AGENT_MAX.without(Perm::Tunnel));
        // Terminal only on the server's side.
        db.set_agent_profile(m.id, rdesk_proto::api::PROFILE_TERMINAL).unwrap();
        let m = db.machine(m.id).unwrap().unwrap();
        assert_eq!(db.agent_grant(&k, &ana, &m).unwrap().unwrap().perms, Perms::TERMINAL);

        // Another computer, not in the key.
        let (other, _) =
            db.register_machine(ana.id, &hex::encode([2u8; 32]), "PC", "linux", Visibility::Private).unwrap();
        assert!(db.agent_grant(&k, &ana, &other).unwrap().unwrap_err().contains("not for this computer"));

        // Revoked: unusable, its tickets void on its computers.
        let (_, revs) = db.revocations(m.id).unwrap();
        assert!(revs.iter().any(|(u, _)| *u == -k.id), "changing the profile ended its sessions");
        assert_eq!(db.revoke_agent_key(k.id).unwrap(), vec![m.id]);
        let k = db.agent_key(k.id).unwrap().unwrap();
        assert!(!k.usable() && !db.agent_token_ok(&secret));
        assert!(db.agent_grant(&k, &ana, &m).unwrap().is_err());
    }

    /// How many times the key's tickets were voided on `machine`.
    fn ended(db: &Db, machine: i64, key: i64) -> i64 {
        db.with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM revocations WHERE machine_id = ?1 AND user_id = ?2",
                params![machine, -key],
                |r| r.get(0),
            )
        })
        .unwrap()
    }

    /// What the server does around a change: snapshot, change, revoke what was lost.
    fn changing(db: &Db, machines: &[i64], f: impl FnOnce()) {
        let before = db.snapshot(Some(machines)).unwrap();
        f();
        db.revoke_lost(before).unwrap();
    }

    #[test]
    fn a_key_reaches_its_computers_and_its_groups_computers_and_loses_them_at_once() {
        let db = Db::memory().unwrap();
        let ana = db.add_user("ana@example.com", false).unwrap();
        let bia = db.add_user("bia@example.com", false).unwrap();
        let reg = |owner: i64, n: u8, name: &str| {
            let (m, _) = db.register_machine(owner, &hex::encode([n; 32]), name, "linux", Visibility::Private).unwrap();
            db.set_agent_profile(m.id, PROFILE_CONTROL).unwrap();
            m.id
        };
        let desk = reg(ana.id, 1, "Desk");
        let (vm, ci) = (reg(bia.id, 2, "VM"), reg(bia.id, 3, "CI"));
        let lab = db.create_group("Lab", bia.id).unwrap();
        db.set_member(lab, ana.id, rdesk_proto::GroupPerms::NONE).unwrap();
        db.set_visibility(vm, Visibility::Shared).unwrap();
        db.set_group_share(vm, lab, PROFILE_CONTROL, None).unwrap();

        // Its computer, and what is shared with its group.
        let (k, _) = db.create_agent_key(ana.id, "CI", &[desk], &[lab], 30).unwrap();
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![desk, vm]);
        assert_eq!(db.agent_key_groups(k.id).unwrap(), vec![lab]);
        let grant = |m: i64| db.agent_grant(&k, &ana, &db.machine(m).unwrap().unwrap()).unwrap();
        // Covered (the host has yet to say it accepts agents), and not covered.
        assert!(grant(vm).unwrap_err().contains("updated"));
        assert!(grant(ci).unwrap_err().contains("not for this computer"));

        // Shared with the group later: it counts, without editing the key.
        db.set_visibility(ci, Visibility::Shared).unwrap();
        changing(&db, &[ci], || db.set_group_share(ci, lab, PROFILE_CONTROL, None).unwrap());
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![desk, vm, ci]);
        assert!(grant(ci).unwrap_err().contains("updated"));
        assert_eq!(db.agent_keys_covering(ci).unwrap(), vec![k.id]);

        // Unshared from the group: it stops counting, and the agent's sessions there end.
        changing(&db, &[ci], || assert!(db.remove_group_share(ci, lab).unwrap()));
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![desk, vm]);
        assert_eq!(ended(&db, ci, k.id), 1);
        assert_eq!((ended(&db, desk, k.id), ended(&db, vm, k.id)), (0, 0));

        // Taken off its list (same secret): it ends there, and only there.
        changing(&db, &db.agent_key_covers(k.id).unwrap(), || db.set_agent_key_scope(k.id, &[], &[lab]).unwrap());
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![vm]);
        assert_eq!((ended(&db, desk, k.id), ended(&db, vm, k.id)), (1, 0));
        // Nothing left at all is refused.
        assert!(db.set_agent_key_scope(k.id, &[], &[]).is_err());

        // Its owner leaves the group: the group's computers stop counting.
        changing(&db, &[vm], || db.remove_member(lab, ana.id).unwrap());
        assert!(db.agent_key_covers(k.id).unwrap().is_empty());
        assert!(grant(vm).unwrap_err().contains("not for this computer"));
        assert_eq!(ended(&db, vm, k.id), 1);
        // Back in, the group counts again (the key still names it).
        db.set_member(lab, ana.id, rdesk_proto::GroupPerms::NONE).unwrap();
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![vm]);

        // The group unbound from the key.
        changing(&db, &[vm], || db.set_agent_key_scope(k.id, &[desk], &[]).unwrap());
        assert_eq!(db.agent_key_covers(k.id).unwrap(), vec![desk]);
        assert_eq!(ended(&db, vm, k.id), 2);

        // A group's whole key coverage, on the group's deletion.
        db.set_agent_key_scope(k.id, &[], &[lab]).unwrap();
        changing(&db, &[vm], || db.delete_group(lab).unwrap());
        assert!(db.agent_key_covers(k.id).unwrap().is_empty());
        assert_eq!(ended(&db, vm, k.id), 3);

        // Revoking reaches what it covered through groups too.
        let lab2 = db.create_group("Lab 2", ana.id).unwrap();
        db.set_group_share(vm, lab2, PROFILE_CONTROL, None).unwrap();
        db.set_agent_key_scope(k.id, &[desk], &[lab2]).unwrap();
        let mut woke = db.revoke_agent_key(k.id).unwrap();
        woke.sort();
        assert_eq!(woke, vec![desk, vm]);
        assert!(db.agent_keys_covering(vm).unwrap().is_empty(), "a revoked key covers nothing");
    }
}
