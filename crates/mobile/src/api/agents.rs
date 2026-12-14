//! AI agents (MCP) from the phone: the account's agent keys (made, listed, revoked), whether
//! a computer one manages lets AI agents in and with which access profile, and a computer's
//! recent sessions, with agents' sessions marked as theirs.
//!
//! As on the desktop (Settings → AI agents, Manage access): a key names its computers and
//! expires, is shown once and the server keeps only its hash; each computer must also allow
//! agents, on the server (here) and on the computer itself.

use anyhow::{Result, anyhow, bail};
use flutter_rust_bridge::frb;
use rdesk_common::account::{Api, Session};
use rdesk_common::i18n::{perms_list, profile_name};
use rdesk_common::{t, tf};
use rdesk_proto::api::{AGENT_KEY_MAX_DAYS, HistoryEntry, NewAgentKey, PROFILE_TERMINAL, UpdateMachine};

use crate::runtime::run;

fn api() -> Result<Api> {
    let s = Session::load().ok_or_else(|| anyhow!(t!("Not signed in.", "Você não entrou.")))?;
    s.api()
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// A server older than AI agents answers 404.
fn too_old(e: anyhow::Error) -> anyhow::Error {
    let text = format!("{e:#}");
    if text.contains("404") || text.contains("Not Found") {
        anyhow!(t!(
            "This server does not know AI agents yet: it must be updated first.",
            "Este servidor ainda não conhece agentes de IA: ele precisa ser atualizado antes."
        ))
    } else {
        e
    }
}

// ---- agent keys ----------------------------------------------------------------------

/// One of the account's agent keys (its secret is never shown again).
#[derive(Debug, Clone)]
pub struct AgentKeyInfo {
    pub id: i64,
    pub name: String,
    /// The first characters of the secret, to recognize it.
    pub prefix: String,
    /// The names of the computers it may reach.
    pub computers: Vec<String>,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_used: Option<i64>,
    pub revoked: bool,
    /// Neither revoked nor expired.
    pub live: bool,
    /// Whole days left (rounded up), when live.
    pub days_left: i64,
}

/// A computer a new key may name: one this account reaches.
#[derive(Debug, Clone)]
pub struct AgentKeyComputer {
    pub machine_id: i64,
    pub name: String,
    /// "on": agents allowed here; "off": not on the server; "refused": the computer
    /// itself refuses them (its own setting, or an rdesk older than agents).
    pub agents: String,
}

#[derive(Debug, Clone)]
pub struct AgentKeys {
    pub keys: Vec<AgentKeyInfo>,
    pub computers: Vec<AgentKeyComputer>,
}

/// The account's agent keys, and the computers a new one may name.
pub async fn agent_keys() -> Result<AgentKeys> {
    let api = api()?;
    let (keys, machines) = run(async move {
        let (keys, machines) = tokio::join!(api.agent_keys(), api.machines());
        Ok((keys.map_err(too_old)?, machines?))
    })
    .await?;
    let now = now();
    let keys = keys
        .into_iter()
        .map(|k| {
            let live = !k.revoked && k.expires_at > now;
            AgentKeyInfo {
                id: k.id,
                name: k.name,
                prefix: k.prefix,
                computers: k.machines.into_iter().map(|m| m.name).collect(),
                created_at: k.created_at,
                expires_at: k.expires_at,
                last_used: k.last_used,
                revoked: k.revoked,
                live,
                days_left: if live { (k.expires_at - now + 86_399) / 86_400 } else { 0 },
            }
        })
        .collect();
    let mut computers: Vec<AgentKeyComputer> = machines
        .into_iter()
        .filter(|m| m.can_access)
        .map(|m| AgentKeyComputer {
            machine_id: m.id,
            agents: if m.agent_profile == 0 {
                "off"
            } else if !m.agents_known || m.agent_cap.is_none() {
                "refused"
            } else {
                "on"
            }
            .into(),
            name: m.name,
        })
        .collect();
    computers.sort_by_key(|c| c.name.to_lowercase());
    Ok(AgentKeys { keys, computers })
}

/// The longest a key may last, in days.
#[frb(sync)]
pub fn agent_key_max_days() -> u32 {
    AGENT_KEY_MAX_DAYS
}

/// Make a key for `machine_ids` lasting `days`. Returns its text, shown only now.
pub async fn create_agent_key(name: String, machine_ids: Vec<i64>, days: u32) -> Result<String> {
    let name = name.trim().to_string();
    if name.is_empty() {
        bail!(t!("Give the key a name.", "Dê um nome à chave."));
    }
    if machine_ids.is_empty() {
        bail!(t!("Choose at least one computer.", "Escolha pelo menos um computador."));
    }
    let req = NewAgentKey { name, machines: machine_ids, expires_in_days: days.clamp(1, AGENT_KEY_MAX_DAYS) };
    let api = api()?;
    let created = run(async move { api.create_agent_key(&req).await.map_err(too_old) }).await?;
    Ok(created.key)
}

/// How to give a key to Claude Code (rdesk installed on the computer the agent runs on).
#[frb(sync)]
pub fn agent_key_setup(key: String) -> String {
    format!("claude mcp add --transport stdio --env RDESK_AGENT_KEY={key} rdesk -- rdesk mcp")
}

/// Revoke a key: agents using it lose access at once, and their sessions end.
pub async fn revoke_agent_key(id: i64) -> Result<()> {
    let api = api()?;
    run(async move { api.revoke_agent_key(id).await }).await
}

// ---- a computer's AI agents ----------------------------------------------------------

/// An access profile, to choose from.
#[derive(Debug, Clone)]
pub struct ProfileChoice {
    pub id: i64,
    /// In the reader's language, with " · asks first" and the like.
    pub name: String,
}

/// Whether AI agents may reach a computer, for who manages it.
#[derive(Debug, Clone)]
pub struct AgentAccess {
    /// The profile agents get there; 0: they are not allowed.
    pub profile: i64,
    pub profiles: Vec<ProfileChoice>,
    /// The profile to start with when turning agents on (the terminal only).
    pub default_profile: i64,
    /// Its rdesk knows AI agents (older ones refuse them).
    pub agents_known: bool,
    /// What its own setting lets agents do at most, as people read it; `None`: it refuses
    /// them now.
    pub computer_allows: Option<String>,
}

/// What AI agents may do on computer `machine_id`.
pub async fn agent_access(machine_id: i64) -> Result<AgentAccess> {
    let api = api()?;
    let (machines, profiles) = run(async move {
        let (machines, profiles) = tokio::join!(api.machines(), api.profiles());
        Ok((machines?, profiles?))
    })
    .await?;
    let m = machines.into_iter().find(|m| m.id == machine_id).ok_or_else(|| {
        anyhow!(t!("This computer is no longer on the server.", "Este computador não está mais no servidor."))
    })?;
    let profiles = profiles
        .iter()
        .map(|p| {
            let mut name = profile_name(p);
            if p.ask {
                name.push_str(t!(" · asks first", " · pergunta antes"));
            }
            if p.hours.is_some() {
                name.push_str(t!(" · some hours", " · em horários"));
            }
            ProfileChoice { id: p.id, name }
        })
        .collect();
    Ok(AgentAccess {
        profile: m.agent_profile,
        profiles,
        default_profile: PROFILE_TERMINAL,
        agents_known: m.agents_known,
        computer_allows: m.agent_cap.map(perms_list),
    })
}

/// Let AI agents reach `machine_id` with `profile` (0: not at all). Agents' sessions there
/// end; they come back with what the new profile allows.
pub async fn set_agent_profile(machine_id: i64, profile: i64) -> Result<()> {
    let api = api()?;
    run(async move {
        let change = UpdateMachine { agent_profile: Some(profile), ..Default::default() };
        let m = api.update_machine(machine_id, &change).await?;
        if m.agent_profile != profile {
            bail!(t!(
                "The server does not know AI agents yet: update the server first.",
                "O servidor ainda não conhece agentes de IA: atualize o servidor antes."
            ));
        }
        Ok(())
    })
    .await
}

// ---- history -------------------------------------------------------------------------

/// One past (or current) session on a computer.
#[derive(Debug, Clone)]
pub struct HistoryItem {
    /// Who: a person, or "AI agent X of Y" for an agent's session.
    pub who: String,
    pub is_agent: bool,
    /// The device, how it got in and what it might do.
    pub detail: String,
    pub started_at: i64,
    /// `None`: still connected.
    pub ended_at: Option<i64>,
}

/// An agent's session as hosts record it: "AI agent <name> (<email>)".
fn agent_of(who: &str) -> Option<(&str, &str)> {
    let rest = who.strip_prefix("AI agent ")?.strip_suffix(')')?;
    let (name, email) = rest.rsplit_once(" (")?;
    Some((name, email))
}

fn history_item(e: HistoryEntry) -> HistoryItem {
    let agent =
        agent_of(&e.who).map(|(name, email)| tf!("AI agent {name} of {email}", "agente de IA {name} de {email}"));
    let method = if e.method == "server ticket (AI agent)" {
        t!("server ticket (AI agent)", "tíquete do servidor (agente de IA)").to_string()
    } else {
        e.method
    };
    let detail = [e.client, method, e.access].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    HistoryItem {
        is_agent: agent.is_some(),
        who: agent.unwrap_or(e.who),
        detail,
        started_at: e.started_at,
        ended_at: e.ended_at,
    }
}

/// The last sessions on `machine_id`, newest first (for who manages it).
pub async fn computer_history(machine_id: i64) -> Result<Vec<HistoryItem>> {
    let api = api()?;
    let list = run(async move { api.history(machine_id).await }).await?;
    Ok(list.into_iter().map(history_item).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(who: &str, method: &str) -> HistoryEntry {
        HistoryEntry {
            who: who.into(),
            client: "laptop".into(),
            method: method.into(),
            access: "terminal".into(),
            started_at: 10,
            ended_at: None,
        }
    }

    #[test]
    fn agent_sessions_are_marked() {
        let a = history_item(entry("AI agent Claude (tests) (ana@example.com)", "server ticket (AI agent)"));
        assert!(a.is_agent);
        assert!(a.who.contains("Claude (tests)") && a.who.contains("ana@example.com"), "{}", a.who);
        let p = history_item(entry("ana@example.com", "server ticket"));
        assert!(!p.is_agent);
        assert_eq!(p.who, "ana@example.com");
        assert_eq!(p.detail, "laptop · server ticket · terminal");
    }
}
