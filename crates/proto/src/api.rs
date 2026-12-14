//! JSON types of the rdesk-server HTTP API, shared by the server and the app.
//!
//! Authentication: `Authorization: Bearer <session token>` (from [`TokenResponse`]).
//! Errors come back as a non-2xx status with an [`ApiError`] body.

use serde::{Deserialize, Serialize};

/// Bumped on incompatible API changes.
pub const API_VERSION: u32 = 1;

pub const PATH_INFO: &str = "/api/info";
pub const PATH_TOKEN: &str = "/api/token";
pub const PATH_ME: &str = "/api/me";
pub const PATH_LOGOUT: &str = "/api/logout";
pub const PATH_ADMIN_USERS: &str = "/api/admin/users";
/// Browser login page; query: `redirect_uri`, `state`, `code_challenge`, `device`.
pub const PATH_LOGIN: &str = "/login";

/// `GET /api/info`, no authentication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub api: u32,
    pub version: String,
    /// The relay clients and hosts use (needs a session token).
    pub relay_url: String,
    /// UDP port of the relay's QUIC address discovery, when enabled.
    pub relay_quic_port: Option<u16>,
    /// Ed25519 public key (hex) the server signs access tickets with.
    pub server_key: String,
    /// Login providers offered on the login page: "google", "github", "dev".
    pub providers: Vec<String>,
}

/// `POST /api/token`: trade the code from the browser login for a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenRequest {
    pub code: String,
    /// PKCE verifier whose SHA-256 (base64url) was sent as `code_challenge`.
    pub code_verifier: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenResponse {
    pub token: String,
    /// Unix seconds; the session cannot be extended past this (log in again).
    pub expires_at: i64,
    pub user: UserInfo,
}

/// `GET /api/me`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserInfo {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub is_admin: bool,
    /// May open sessions on other computers (off: only their own computers are reached,
    /// by others). Older servers do not send it: allowed.
    #[serde(default = "yes")]
    pub can_connect: bool,
}

fn yes() -> bool {
    true
}

/// The server's refusal of a ticket for an account that may not open sessions (the app
/// treats it as final).
pub const NO_CONNECT_ACCOUNT: &str = "your account cannot open sessions on other computers";
/// Likewise, for a request from a computer whose app may only be reached.
pub const NO_CONNECT_COMPUTER: &str = "the app on this computer cannot open sessions on other computers";

/// `GET /api/admin/users` (system admins only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdminUser {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub is_admin: bool,
    pub disabled: bool,
    /// Has finished the 2FA setup (TOTP and/or passkeys).
    pub has_totp: bool,
    pub passkeys: u32,
    pub created_at: i64,
    pub last_login: Option<i64>,
    /// See [`UserInfo::can_connect`].
    #[serde(default = "yes")]
    pub can_connect: bool,
}

/// `POST /api/admin/users`: allow an e-mail to log in.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddUser {
    pub email: String,
    #[serde(default)]
    pub is_admin: bool,
}

/// `PATCH /api/admin/users/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateUser {
    #[serde(default)]
    pub is_admin: Option<bool>,
    #[serde(default)]
    pub disabled: Option<bool>,
    /// Forget their second factors (authenticator and passkeys) and end their sessions:
    /// their next sign-in sets up a new one (a lost phone). Older servers ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reset_second_factor: bool,
    /// See [`UserInfo::can_connect`]. Older servers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_connect: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
}

// ---------------------------------------------------------------------------
// Machines, sharing, groups, tickets (phase 3)
// ---------------------------------------------------------------------------

pub const PATH_MACHINES: &str = "/api/machines";
pub const PATH_GROUPS: &str = "/api/groups";
/// Access profiles: named sets of permissions that shares grant (everyone reads them,
/// system admins change them).
pub const PATH_PROFILES: &str = "/api/profiles";
/// Everyone on the server (to pick whom to share with).
pub const PATH_USERS: &str = "/api/users";
pub const PATH_ADMIN_MACHINES: &str = "/api/admin/machines";
/// The machine's own long poll (authenticated with the machine token).
pub const PATH_AGENT_SYNC: &str = "/api/agent/sync";

/// Signed by the host key when registering, proving the app runs on that machine.
pub const REGISTER_DOMAIN: &[u8] = b"rdesk-register-v1";

/// What the registration signature covers.
pub fn register_message(user_id: i64, endpoint: &[u8; 32], timestamp: i64) -> Vec<u8> {
    let mut m = REGISTER_DOMAIN.to_vec();
    m.extend_from_slice(&user_id.to_le_bytes());
    m.extend_from_slice(endpoint);
    m.extend_from_slice(&timestamp.to_le_bytes());
    m
}

/// The header with a presence proof: the app making the request runs on that computer.
pub const HEADER_HERE: &str = "x-rdesk-here";
/// Signed by the host key for a presence proof.
pub const HERE_DOMAIN: &[u8] = b"rdesk-here-v1";
/// A presence proof counts this long (seconds, either way: clocks drift).
pub const HERE_MAX_AGE: i64 = 300;

/// What a presence proof allows on the computer it was signed on, whoever is signed in
/// there: seeing it (its owner and who it is shared with), or managing it like its
/// managers do (the app asks for the system's administrator first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Here {
    View,
    Manage,
}

impl Here {
    fn byte(self) -> u8 {
        match self {
            Here::View => 1,
            Here::Manage => 2,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Here::View => "view",
            Here::Manage => "manage",
        }
    }
}

/// A presence proof, as sent in [`HEADER_HERE`]: `scope.user.timestamp.endpoint.signature`
/// (the last two in hex).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HereProof {
    pub scope: Here,
    pub user_id: i64,
    pub timestamp: i64,
    /// The host ID of the computer.
    pub endpoint: [u8; 32],
    pub signature: [u8; 64],
}

impl HereProof {
    /// What the signature covers.
    pub fn message(scope: Here, user_id: i64, endpoint: &[u8; 32], timestamp: i64) -> Vec<u8> {
        let mut m = HERE_DOMAIN.to_vec();
        m.push(scope.byte());
        m.extend_from_slice(&user_id.to_le_bytes());
        m.extend_from_slice(endpoint);
        m.extend_from_slice(&timestamp.to_le_bytes());
        m
    }

    pub fn signed_message(&self) -> Vec<u8> {
        Self::message(self.scope, self.user_id, &self.endpoint, self.timestamp)
    }

    pub fn to_header(&self) -> String {
        format!(
            "{}.{}.{}.{}.{}",
            self.scope.as_str(),
            self.user_id,
            self.timestamp,
            hex_encode(&self.endpoint),
            hex_encode(&self.signature)
        )
    }

    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.trim().split('.');
        let scope = match it.next()? {
            "view" => Here::View,
            "manage" => Here::Manage,
            _ => return None,
        };
        let user_id = it.next()?.parse().ok()?;
        let timestamp = it.next()?.parse().ok()?;
        let endpoint = hex_decode(it.next()?)?.try_into().ok()?;
        let signature = hex_decode(it.next()?)?.try_into().ok()?;
        if it.next().is_some() {
            return None;
        }
        Some(Self { scope, user_id, timestamp, endpoint, signature })
    }
}

fn hex_encode(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    /// Only whoever registered it.
    #[default]
    Private,
    /// Also the users and groups it is shared with.
    Shared,
    /// Everyone on the server.
    Everyone,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserRef {
    pub id: i64,
    pub email: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupRef {
    pub id: i64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub id: i64,
    /// Host ID (hex).
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    pub owner: UserRef,
    pub visibility: Visibility,
    /// Connected to the server's relay right now.
    pub online: bool,
    /// Someone is controlling it.
    pub in_session: bool,
    pub last_seen: Option<i64>,
    /// Addresses it reported (LAN, public): tried directly before the relay.
    pub addrs: Vec<String>,
    /// The requesting user may connect.
    pub can_access: bool,
    /// What the requesting user may do there.
    pub access: crate::Access,
    /// The requesting user registered it (may also unregister it and choose its managers).
    pub is_owner: bool,
    /// The requesting user may rename it, change who sees it, share it, see its history.
    pub can_manage: bool,
    /// It also lets people in with its own password or SSH key on the local network (or
    /// Tailscale), without the server's permission.
    #[serde(default)]
    pub direct: bool,
    /// The rdesk version it runs (from its last sync).
    #[serde(default)]
    pub version: String,
    /// Gets released versions with the test computers.
    #[serde(default)]
    pub ring: Ring,
    /// The request proved it comes from this computer (see [`HereProof`]): whoever is
    /// signed in there sees it, and may manage it with [`Here::Manage`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub here: Option<Here>,
    /// Its network cards are known: another computer on its network can wake it
    /// ([`PATH_MACHINES`]`/{id}/wake`).
    #[serde(default)]
    pub can_wake: bool,
    /// What the requesting user may do there, in detail (`access` is the coarse view).
    #[serde(default)]
    pub perms: crate::Perms,
    /// It runs an rdesk too old to apply the requesting user's access exactly: they get
    /// less (`perms`) until it updates.
    #[serde(default)]
    pub narrowed: bool,
    /// With [`Visibility::Everyone`]: the access profile everyone gets.
    #[serde(default = "default_profile")]
    pub everyone_profile: i64,
    /// The app on it may open sessions on other computers (off: it is only reached). Set by
    /// who manages it; its own settings can also turn it off. Older servers: allowed.
    #[serde(default = "yes")]
    pub opens_sessions: bool,
    /// AI agents (MCP) may reach it with this access profile, through the agent keys of
    /// people who may reach it themselves; 0: off, the default. Set by who manages it.
    #[serde(default)]
    pub agent_profile: i64,
    /// What the computer itself lets AI agents do, at most (its own setting); `None`: it
    /// refuses them, or its rdesk does not know them ([`Machine::agents_known`]).
    #[serde(default)]
    pub agent_cap: Option<crate::Perms>,
    /// Its rdesk knows AI agents (older ones refuse them).
    #[serde(default)]
    pub agents_known: bool,
}

fn default_profile() -> i64 {
    PROFILE_CONTROL
}

/// The built-in profiles, one per [`ShareRole`] (their ids never change).
pub const PROFILE_CONTROL: i64 = 1;
pub const PROFILE_VIEW: i64 = 2;
pub const PROFILE_FILES: i64 = 3;
pub const PROFILE_TERMINAL: i64 = 4;

/// When a profile lets people in: some days of the week, between two times of day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hours {
    /// Bit 0 Monday … bit 6 Sunday.
    pub days: u8,
    /// Minutes after midnight. `to <= from` runs past midnight (into the next day); equal
    /// times mean the whole day.
    pub from: u16,
    pub to: u16,
    /// The times' time zone, as minutes east of UTC (-180 for Brasília).
    pub utc_offset: i16,
}

impl Hours {
    const DAY: i64 = 86_400;

    fn length(&self) -> i64 {
        let (from, to) = (self.from as i64 % 1440, self.to as i64 % 1440);
        let m = (to - from).rem_euclid(1440);
        (if m == 0 { 1440 } else { m }) * 60
    }

    /// The window `t` falls in, as `(start, end)` (Unix seconds), if any.
    pub fn window_at(&self, t: i64) -> Option<(i64, i64)> {
        let utc = self.utc_offset as i64 * 60;
        let local = t + utc;
        let midnight = local.div_euclid(Self::DAY) * Self::DAY;
        // Today's window, or yesterday's running past midnight.
        for day in [midnight, midnight - Self::DAY] {
            // 1970-01-01 was a Thursday (Monday is 0).
            let weekday = (day.div_euclid(Self::DAY) + 3).rem_euclid(7);
            if self.days & (1 << weekday) == 0 {
                continue;
            }
            let start = day + (self.from as i64 % 1440) * 60;
            let end = start + self.length();
            if (start..end).contains(&local) {
                return Some((start - utc, end - utc));
            }
        }
        None
    }

    pub fn allows(&self, t: i64) -> bool {
        self.window_at(t).is_some()
    }
}

/// `GET` [`PATH_PROFILES`]: what a share can grant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub id: i64,
    pub name: String,
    pub perms: crate::Perms,
    /// Ask the person at the computer before each session (nobody there: no session).
    #[serde(default)]
    pub ask: bool,
    /// Only at these times (always when `None`).
    #[serde(default)]
    pub hours: Option<Hours>,
    /// One of the built-in profiles (cannot be changed or deleted).
    #[serde(default)]
    pub builtin: Option<ShareRole>,
}

impl Profile {
    /// The four built-in profiles, as servers before profiles grant them.
    pub fn builtins() -> Vec<Profile> {
        ShareRole::ALL
            .into_iter()
            .map(|r| Profile {
                id: r.profile(),
                name: r.label().into(),
                perms: r.perms(),
                ask: false,
                hours: None,
                builtin: Some(r),
            })
            .collect()
    }
}

/// `POST` [`PATH_PROFILES`], `PUT` [`PATH_PROFILES`]`/{id}` (system admins).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetProfile {
    pub name: String,
    pub perms: crate::Perms,
    #[serde(default)]
    pub ask: bool,
    #[serde(default)]
    pub hours: Option<Hours>,
}

/// What a share grants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ShareRole {
    /// Screen, keyboard and mouse, clipboard, files.
    #[default]
    Control,
    /// Watch the screen only.
    View,
    /// Files only (no screen).
    Files,
    /// A terminal only (no screen): for servers and boards without a desktop.
    Terminal,
}

impl ShareRole {
    pub const ALL: [ShareRole; 4] = [ShareRole::Control, ShareRole::View, ShareRole::Files, ShareRole::Terminal];

    /// Its built-in profile.
    pub fn profile(self) -> i64 {
        match self {
            ShareRole::Control => PROFILE_CONTROL,
            ShareRole::View => PROFILE_VIEW,
            ShareRole::Files => PROFILE_FILES,
            ShareRole::Terminal => PROFILE_TERMINAL,
        }
    }

    pub fn perms(self) -> crate::Perms {
        crate::Perms::from_access(self.access())
    }

    /// The role closest to `p` without giving more (for apps that only know roles): full
    /// control only for everything. Nothing fits (a profile without the screen, files or
    /// terminal): view only.
    pub fn closest(p: crate::Perms) -> ShareRole {
        ShareRole::ALL.into_iter().find(|r| p.covers(r.perms())).unwrap_or(ShareRole::View)
    }

    pub fn access(self) -> crate::Access {
        match self {
            ShareRole::Control => crate::Access::FULL,
            ShareRole::View => crate::Access::VIEW,
            ShareRole::Files => crate::Access::FILES,
            ShareRole::Terminal => crate::Access::TERMINAL,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ShareRole::Control => "control",
            ShareRole::View => "view",
            ShareRole::Files => "files",
            ShareRole::Terminal => "terminal",
        }
    }

    pub fn parse(s: &str) -> Option<ShareRole> {
        match s {
            "control" => Some(ShareRole::Control),
            "view" => Some(ShareRole::View),
            "files" => Some(ShareRole::Files),
            "terminal" => Some(ShareRole::Terminal),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ShareRole::Control => "full control",
            ShareRole::View => "view only",
            ShareRole::Files => "files only",
            ShareRole::Terminal => "terminal only",
        }
    }
}

/// `POST /api/machines`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterMachine {
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    pub visibility: Visibility,
    pub timestamp: i64,
    /// Hex Ed25519 signature of [`register_message`] by the host key.
    pub signature: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registered {
    pub machine: Machine,
    /// The machine's own credential (relay + sync); keep it secret.
    pub token: String,
    /// Hex public key that signs tickets.
    pub server_key: String,
    pub relay_url: String,
    pub server_name: String,
}

/// `PATCH /api/machines/{id}`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateMachine {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub visibility: Option<Visibility>,
    /// The profile everyone gets with [`Visibility::Everyone`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everyone_profile: Option<i64>,
    /// See [`Machine::opens_sessions`]. Older servers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opens_sessions: Option<bool>,
    /// See [`Machine::agent_profile`] (0: AI agents off). Older servers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<i64>,
}

/// `GET`/`PUT /api/machines/{id}/shares`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Shares {
    /// For apps that only know roles: each line's [`ShareRole::closest`].
    pub users: Vec<(UserRef, ShareRole)>,
    pub groups: Vec<(GroupRef, ShareRole)>,
    /// The whole list (`None` from servers before profiles: they only know roles, and
    /// shares that do not end).
    #[serde(default)]
    pub lines: Option<Vec<ShareLine>>,
}

/// One person or group a computer is shared with.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShareLine {
    pub to: ShareTo,
    pub profile: i64,
    /// The share ends then (Unix seconds).
    #[serde(default)]
    pub until: Option<i64>,
    /// The profile's name (to show the list without loading the profiles).
    #[serde(default)]
    pub profile_name: String,
}

/// A share's profile, as people read it: the built-in ones in the reader's words (`role`
/// names them), the others by their name.
pub fn builtin_role(profile: i64) -> Option<ShareRole> {
    ShareRole::ALL.into_iter().find(|r| r.profile() == profile)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ShareTo {
    User(UserRef),
    Group(GroupRef),
}

/// [`ShareLine`] as it is sent: ids only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShareSpec {
    /// A user id, or a group id with `group`.
    pub id: i64,
    #[serde(default)]
    pub group: bool,
    pub profile: i64,
    #[serde(default)]
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SetShares {
    /// `(user id, role)`. Servers with profiles use `lines` instead when it is there.
    pub users: Vec<(i64, ShareRole)>,
    /// `(group id, role)`.
    pub groups: Vec<(i64, ShareRole)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<ShareSpec>>,
}

impl SetShares {
    /// The list, from `lines` or else from the roles.
    pub fn specs(&self) -> Vec<ShareSpec> {
        if let Some(l) = &self.lines {
            return l.clone();
        }
        let line = |group: bool| {
            move |(id, r): &(i64, ShareRole)| ShareSpec { id: *id, group, profile: r.profile(), until: None }
        };
        self.users.iter().map(line(false)).chain(self.groups.iter().map(line(true))).collect()
    }

    /// Both forms, so older servers (roles) and newer ones (lines) read the same list.
    pub fn from_specs(specs: Vec<ShareSpec>, role_of: impl Fn(i64) -> ShareRole) -> SetShares {
        let roles = |group: bool| -> Vec<(i64, ShareRole)> {
            specs.iter().filter(|s| s.group == group).map(|s| (s.id, role_of(s.profile))).collect()
        };
        SetShares { users: roles(false), groups: roles(true), lines: Some(specs.clone()) }
    }
}

/// `GET`/`PUT /api/machines/{id}/managers` (owner only): who else may manage it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Managers {
    pub users: Vec<UserRef>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SetManagers {
    pub users: Vec<i64>,
}

/// One session on a computer, as its host reported it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccessRecord {
    /// The host's session id (hex), to update the record when it ends.
    pub session: String,
    /// The server user (sessions through a ticket); `None` for a local login on the LAN.
    pub user_id: Option<i64>,
    /// User e-mail or the client's computer name.
    pub who: String,
    pub client: String,
    /// "server ticket", "password", "key …".
    pub method: String,
    pub access: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

/// `GET /api/machines/{id}/history`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub who: String,
    pub client: String,
    pub method: String,
    pub access: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

/// `POST /api/machines/{id}/ticket`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketRequest {
    /// The endpoint ID (hex) the client will connect from.
    pub client: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketResponse {
    /// Base64url of the signed ticket.
    pub ticket: String,
    pub expires_at: i64,
    pub machine: Machine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GroupRole {
    /// Manages the group (members, roles, name).
    Admin,
    Member,
}

impl GroupRole {
    /// For apps that only know roles: admin only with every permission.
    pub fn of(p: crate::GroupPerms) -> GroupRole {
        if p.is_admin() { GroupRole::Admin } else { GroupRole::Member }
    }

    pub fn perms(self) -> crate::GroupPerms {
        match self {
            GroupRole::Admin => crate::GroupPerms::ALL,
            GroupRole::Member => crate::GroupPerms::NONE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMember {
    pub user: UserRef,
    pub role: GroupRole,
    /// What they may do in the group (`role` is the coarse view; servers before group
    /// permissions send none, see [`GroupMember::perms`]).
    #[serde(default, rename = "perms")]
    pub group_perms: Option<crate::GroupPerms>,
}

impl GroupMember {
    pub fn perms(&self) -> crate::GroupPerms {
        self.group_perms.unwrap_or(self.role.perms())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// The requesting user's role (`None` for a system admin looking from outside).
    pub my_role: Option<GroupRole>,
    /// What the requesting user may do in it (everything for a system admin; servers before
    /// group permissions send none, see [`Group::my_perms`]).
    #[serde(default, rename = "my_perms")]
    pub my_group_perms: Option<crate::GroupPerms>,
    pub members: Vec<GroupMember>,
    /// How many computers [`PATH_GROUPS`]`/{id}/machines` lists for the requesting user
    /// (0 from servers before it).
    #[serde(default)]
    pub machine_count: u32,
}

impl Group {
    pub fn my_perms(&self) -> crate::GroupPerms {
        self.my_group_perms.unwrap_or(match self.my_role {
            Some(r) => r.perms(),
            None => crate::GroupPerms::NONE,
        })
    }
}

/// `GET` [`PATH_GROUPS`]`/{id}/machines` (its members and system admins): a computer shared
/// with the group, as the requesting user sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMachine {
    pub machine: Machine,
    /// What the group's members may do there.
    pub role: ShareRole,
    /// The share lets the group in now. A private computer keeps its shares but lets nobody in
    /// through them: only whoever manages it sees it listed then (to share it again).
    pub active: bool,
    /// The group's access profile there (`role` is the coarse view; 0 from servers before
    /// profiles).
    #[serde(default)]
    pub profile: i64,
    #[serde(default)]
    pub until: Option<i64>,
}

/// `PUT` [`PATH_GROUPS`]`/{id}/machines/{machine}`: share a computer one manages with the
/// group, or change how; a private computer becomes shared.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GroupShare {
    pub profile: i64,
    #[serde(default)]
    pub until: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewGroup {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddMember {
    pub email: String,
    pub role: GroupRole,
    /// Servers with group permissions use these instead of `role` when given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perms: Option<crate::GroupPerms>,
}

impl AddMember {
    pub fn new(email: String, perms: crate::GroupPerms) -> AddMember {
        AddMember { email, role: GroupRole::of(perms), perms: Some(perms) }
    }

    pub fn perms(&self) -> crate::GroupPerms {
        self.perms.unwrap_or(self.role.perms())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetRole {
    pub role: GroupRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perms: Option<crate::GroupPerms>,
}

impl SetRole {
    pub fn new(perms: crate::GroupPerms) -> SetRole {
        SetRole { role: GroupRole::of(perms), perms: Some(perms) }
    }

    pub fn perms(&self) -> crate::GroupPerms {
        self.perms.unwrap_or(self.role.perms())
    }
}

/// `POST /api/agent/sync`: the machine reports itself and waits (up to ~25 s) for news.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentSync {
    /// Last [`AgentSyncReply::cursor`] seen (0 at start).
    pub cursor: i64,
    pub addrs: Vec<String>,
    pub os: String,
    pub version: String,
    pub in_session: bool,
    /// Sessions that started or ended since the last sync.
    #[serde(default)]
    pub sessions: Vec<AccessRecord>,
    /// The ticket key (hex) the host trusts as current; the server answers at once when
    /// it changed (key rotation).
    #[serde(default)]
    pub server_key: String,
    /// Direct access is on: its own password or key also open it on the local network.
    #[serde(default)]
    pub direct: bool,
    /// The newest update offer the host has already seen (its version): the server answers
    /// at once only when there is a newer one.
    #[serde(default)]
    pub update_seen: String,
    /// Its network cards on local networks ("aa:bb:cc:dd:ee:ff"), to be woken up later.
    #[serde(default)]
    pub macs: Vec<String>,
    /// The host applies tickets' detailed permissions ([`crate::Perms`]); 0: only the
    /// coarse access, so the server narrows what it grants there.
    #[serde(default)]
    pub perms_rev: u16,
    /// The host knows AI agents ([`AGENTS_REV`]); 0: an older one, which refuses them.
    #[serde(default)]
    pub agents_rev: u16,
    /// What this computer's own setting lets AI agents do, at most (`None`: it refuses them).
    #[serde(default)]
    pub agent_cap: Option<crate::Perms>,
}

/// What [`AgentSync::perms_rev`] hosts of this version report.
pub const PERMS_REV: u16 = 1;
/// What [`AgentSync::agents_rev`] hosts of this version report.
pub const AGENTS_REV: u16 = 1;

/// Wake a computer on this one's network: send Wake-on-LAN packets for `macs`, also to the
/// broadcast address of the networks of `addrs` (the sleeping computer's last addresses).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WakeRequest {
    pub macs: Vec<String>,
    pub addrs: Vec<String>,
}

/// Answer to `POST /api/machines/{id}/wake`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WakeReply {
    /// How many computers on its network were asked to send the packets.
    pub helpers: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSyncReply {
    pub cursor: i64,
    /// Every revocation of the last 12 h (tickets can not be older).
    pub revocations: Vec<Revocation>,
    pub machine: Machine,
    /// Keys (hex) whose tickets are valid: the current one first, then the previous one
    /// for a while after a rotation.
    #[serde(default)]
    pub server_keys: Vec<String>,
    /// The version released for this computer, if any.
    #[serde(default)]
    pub update: Option<UpdateOffer>,
    /// Computers on this one's network to wake up.
    #[serde(default)]
    pub wake: Vec<WakeRequest>,
}

/// Tickets of `user_id` issued at or before `before` are void on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub user_id: i64,
    pub before: i64,
}

// ---------------------------------------------------------------------------
// Adding a computer without signing in on it: the owner's e-mail (approved in the app)
// or an enrollment key (no approval).
// ---------------------------------------------------------------------------

/// No authentication: the host proves it holds its key by signing [`enroll_message`].
pub const PATH_ENROLL: &str = "/api/enroll";
/// Computers waiting for approval (the requesting user's, plus ownerless ones for admins).
pub const PATH_MACHINE_REQUESTS: &str = "/api/machine-requests";
pub const PATH_ENROLL_KEYS: &str = "/api/enroll-keys";

/// Signed by the host key when it asks to be added.
pub const ENROLL_DOMAIN: &[u8] = b"rdesk-enroll-v1";
/// Longest the server holds an enrollment request open waiting for the approval.
pub const ENROLL_MAX_WAIT_SECS: u32 = 25;
/// Enrollment keys start with this, so they are recognizable in config files.
pub const ENROLL_KEY_PREFIX: &str = "rdk_";

/// What the enrollment signature covers.
pub fn enroll_message(endpoint: &[u8; 32], timestamp: i64) -> Vec<u8> {
    let mut m = ENROLL_DOMAIN.to_vec();
    m.extend_from_slice(endpoint);
    m.extend_from_slice(&timestamp.to_le_bytes());
    m
}

/// The code shown on the host and next to the request in the app, to tell computers
/// apart before approving: the first 8 hex digits of the host ID, `3F2A-91C0`.
pub fn approval_code(endpoint_hex: &str) -> String {
    let h: String = endpoint_hex.chars().filter(char::is_ascii_hexdigit).take(8).collect::<String>().to_uppercase();
    if h.len() < 8 { h } else { format!("{}-{}", &h[..4], &h[4..]) }
}

/// `POST /api/enroll`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnrollRequest {
    pub endpoint_id: String,
    pub name: String,
    pub os: String,
    pub timestamp: i64,
    /// Hex Ed25519 signature of [`enroll_message`] by the host key.
    pub signature: String,
    /// Who should own it (approves it in the app). `None` with no key: the system admins.
    #[serde(default)]
    pub owner: Option<String>,
    /// An enrollment key: registered at once, owned by whoever created the key.
    #[serde(default)]
    pub key: Option<String>,
    /// How long the server may wait for the approval before answering "pending"
    /// (at most [`ENROLL_MAX_WAIT_SECS`]).
    #[serde(default)]
    pub wait_secs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum EnrollReply {
    Registered(Box<Registered>),
    /// Waiting for the owner (or an admin) to approve it; ask again.
    Pending {
        code: String,
    },
    /// The owner refused it.
    Rejected,
}

/// `GET /api/machine-requests`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineRequest {
    pub id: i64,
    pub endpoint_id: String,
    /// See [`approval_code`].
    pub code: String,
    pub name: String,
    pub os: String,
    /// `None`: asked without an owner, for the system admins.
    pub owner: Option<UserRef>,
    pub created_at: i64,
    pub last_seen: i64,
}

/// `POST /api/machine-requests/{id}/approve`: whoever approves owns it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveMachine {
    #[serde(default)]
    pub name: Option<String>,
    pub visibility: Visibility,
}

/// `GET /api/enroll-keys`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnrollKey {
    pub id: i64,
    pub name: String,
    /// The first characters, to recognize it (`rdk_AbC1…`).
    pub prefix: String,
    /// Can add many computers (otherwise only one).
    pub reusable: bool,
    /// What the computers it adds start with.
    pub visibility: Visibility,
    pub shares: Shares,
    pub created_at: i64,
    pub expires_at: i64,
    /// Computers added with it.
    pub uses: i64,
    pub revoked: bool,
}

/// `POST /api/enroll-keys`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewEnrollKey {
    pub name: String,
    #[serde(default)]
    pub reusable: bool,
    /// 1 to 365.
    pub expires_in_days: u32,
    pub visibility: Visibility,
    #[serde(default)]
    pub shares: SetShares,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedEnrollKey {
    /// Shown only now: the server keeps just its hash.
    pub key: String,
    pub info: EnrollKey,
}

// ---- updates (phase 8) ------------------------------------------------------------

/// `GET` (admins): versions found on GitHub and what is released.
pub const PATH_ADMIN_RELEASES: &str = "/api/admin/releases";
/// `GET ?machine=<host ID>`, no authentication: the version released for that computer
/// (for the Linux updater, which runs apart from the host).
pub const PATH_UPDATE_LATEST: &str = "/api/update/latest";

/// What a computer may update to: the release manifest and its signature as published.
/// The host checks the signature with the keys built into it, so the server can not
/// hand it anything rdesk did not sign; files come from `download_base` + their name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub version: String,
    /// `release.json`, exactly as signed.
    pub manifest: String,
    /// `release.json.sig` (hex).
    pub signature: String,
    pub download_base: String,
}

/// Which computers get a released version first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Ring {
    /// Test computers (marked by an admin).
    Test,
    #[default]
    All,
}

/// `GET /api/admin/releases`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Releases {
    /// Newest first.
    pub releases: Vec<ReleaseInfo>,
    /// Released to the test computers (they also get what is released to everyone).
    pub test: Option<String>,
    /// Released to everyone.
    pub all: Option<String>,
    /// This server's version.
    pub server_version: String,
    /// When GitHub was last asked, and what went wrong if it failed.
    pub last_check: Option<i64>,
    pub check_error: Option<String>,
    /// The server can update itself (systemd, not a container).
    #[serde(default)]
    pub server_can_update: bool,
    /// What its last update did ("updated to 0.4.0", "installing 0.4.1…", an error).
    #[serde(default)]
    pub server_update: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    /// The release notes (GitHub's text).
    pub notes: String,
    pub published_at: i64,
    pub protocol: u16,
    /// Platforms it has files for.
    pub platforms: Vec<String>,
    /// Computers running it now.
    pub running: usize,
}

/// `POST /api/admin/releases/{version}/release`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ReleaseTo {
    pub ring: Ring,
}

/// `PUT /api/admin/machines/{id}/ring`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SetRing {
    pub ring: Ring,
}

// ---- AI agents (MCP) ----------------------------------------------------------------

/// `GET` (a user's own agent keys), `POST` ([`NewAgentKey`], answered with
/// [`CreatedAgentKey`]); `DELETE …/{id}` revokes one.
pub const PATH_AGENT_KEYS: &str = "/api/agent-keys";
/// With an agent key as the bearer token: who it is ([`AgentWho`]).
pub const PATH_MCP_ME: &str = "/api/mcp/me";
/// With an agent key: the computers it may reach ([`AgentComputer`]); `POST …/{id}/ticket`
/// ([`TicketRequest`]) for a session there.
pub const PATH_MCP_MACHINES: &str = "/api/mcp/machines";
/// With an agent key: `POST` one action of the agent for the server's audit log
/// ([`AgentLog`]).
pub const PATH_MCP_LOG: &str = "/api/mcp/log";
/// Agent keys start with this; then the server's address (hex), a dot, the secret.
pub const AGENT_KEY_PREFIX: &str = "rdagent_";
/// An agent key lasts at most this many days.
pub const AGENT_KEY_MAX_DAYS: u32 = 365;
/// An agent's ticket lasts at most this long (it asks for a new one after that).
pub const AGENT_TICKET_SECS: i64 = 3600;

/// A key's text: [`AGENT_KEY_PREFIX`], the server's address, the secret.
pub fn agent_key_text(server: &str, secret: &str) -> String {
    let hex: String = server.trim_end_matches('/').bytes().map(|b| format!("{b:02x}")).collect();
    format!("{AGENT_KEY_PREFIX}{hex}.{secret}")
}

/// The server's address and the secret in a key's text (`None`: not an agent key).
pub fn parse_agent_key(key: &str) -> Option<(String, String)> {
    let rest = key.trim().strip_prefix(AGENT_KEY_PREFIX)?;
    let (hex, secret) = rest.split_once('.')?;
    if hex.len() % 2 != 0 || secret.is_empty() {
        return None;
    }
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    let server = String::from_utf8(bytes).ok().filter(|s| !s.is_empty())?;
    Some((server, secret.to_string()))
}

/// An agent key as its owner sees it (the secret is never shown again).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentKey {
    pub id: i64,
    pub name: String,
    /// The first characters of the secret, to recognize it.
    pub prefix: String,
    /// The computers chosen one by one (each also needs AI agents on, there and on the
    /// server).
    pub machines: Vec<MachineRef>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used: Option<i64>,
    pub revoked: bool,
    /// Groups it covers: every computer shared with one counts, while the key's owner is a
    /// member (older servers: none).
    #[serde(default)]
    pub groups: Vec<GroupRef>,
    /// The computers it reaches through its groups now, besides [`AgentKey::machines`].
    #[serde(default)]
    pub via_groups: Vec<MachineRef>,
    /// Its computers and groups can be changed ([`EditAgentKey`]); older servers: no.
    #[serde(default)]
    pub editable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineRef {
    pub id: i64,
    pub name: String,
}

/// `POST` [`PATH_AGENT_KEYS`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewAgentKey {
    pub name: String,
    /// Computers the creator may reach.
    pub machines: Vec<i64>,
    /// 1 to [`AGENT_KEY_MAX_DAYS`].
    pub expires_in_days: u32,
    /// Groups the creator is a member of (older servers ignore them).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<i64>,
}

/// `PUT` [`PATH_AGENT_KEYS`]`/{id}`: a key's computers and groups, all of them (its secret,
/// name and expiry stay). Computers or groups it no longer covers end its sessions there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditAgentKey {
    pub machines: Vec<i64>,
    #[serde(default)]
    pub groups: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedAgentKey {
    /// Shown only now: the server keeps just its hash.
    pub key: String,
    pub info: AgentKey,
}

/// [`PATH_MCP_ME`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentWho {
    pub key_id: i64,
    pub key_name: String,
    pub user: UserRef,
    pub server_name: String,
    /// The relay (the agent key is its token).
    pub relay_url: String,
    pub expires_at: i64,
}

/// A computer an agent key may reach, with what the agent may do there now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentComputer {
    pub id: i64,
    pub name: String,
    pub os: String,
    pub endpoint_id: String,
    pub addrs: Vec<String>,
    pub online: bool,
    /// Someone (or another agent) is connected to it now.
    pub in_session: bool,
    /// What the agent may do there (none: see `blocked`).
    pub perms: crate::Perms,
    /// The person at the computer is asked first.
    pub ask: bool,
    /// Why the agent cannot reach it now, if it cannot.
    pub blocked: Option<String>,
}

/// `POST` [`PATH_MCP_LOG`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentLog {
    pub machine: i64,
    pub action: String,
}
