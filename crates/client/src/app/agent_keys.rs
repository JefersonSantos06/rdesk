//! Settings → AI agents: the agent keys (made, listed, revoked) with which `rdesk mcp` lets
//! an AI agent act on chosen computers, and everything else an agent needs, from here.
//!
//! A key names its computers and groups (every computer shared with the group counts, while
//! one is a member) and expires; it is shown once and the server keeps only its hash. Its
//! computers and groups can be changed later, keeping the same key.
//!
//! Each computer must also allow agents, on the server and on the computer itself. This
//! panel does both where its user may: saving a key turns agents on (with the profile
//! chosen) on the computers they manage, and each key lists what is still missing on each
//! computer, with "Turn on there" where their access there is enough to do it by hand (a
//! short session does it, see [`crate::agents`]).
//!
//! The key can be saved on this computer: `rdesk mcp` then needs no key in any MCP client's
//! settings (Claude Code, Codex, Cursor, Gemini…), and Claude Code can be set up with a click.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use egui::{CornerRadius, Margin, RichText, Stroke, Ui, Vec2};
use rdesk_common::account::Session;
use rdesk_common::{config, t, tf};
use rdesk_proto::api::{
    AGENT_KEY_MAX_DAYS, AgentKey, EditAgentKey, Group, Machine, MachineRef, NewAgentKey, PROFILE_TERMINAL, Profile,
    UpdateMachine,
};

use super::access::agent_profile_menu;
use super::account::{now, rows_card, spawn};
use super::add_computer::copy_box;
use crate::ui::{self, Tone, icons, size, space};

/// What the panel shows and offers to choose from.
struct Loaded {
    keys: Vec<AgentKey>,
    /// The computers the user may reach.
    machines: Vec<Machine>,
    /// The groups the user is a member of.
    groups: Vec<Group>,
    /// The access profiles agents may get.
    profiles: Vec<Profile>,
}

type Load = Result<Loaded, String>;

struct Form {
    /// Changing this key's computers and groups (its name and expiry stay); `None`: a new key.
    editing: Option<i64>,
    name: String,
    days: u32,
    machines: BTreeSet<i64>,
    groups: BTreeSet<i64>,
    /// The profile agents get on the computers of the key that the user manages and where
    /// they are off.
    profile: i64,
    error: Option<String>,
}

/// What saving the form did: the new key's text (shown once), and what could not be done.
struct Saved {
    created: Option<String>,
    notes: Vec<String>,
}

pub(super) struct AgentKeysPanel {
    keys: Option<Load>,
    job: Option<Receiver<Load>>,
    form: Option<Form>,
    create_job: Option<Receiver<Result<Saved, String>>>,
    /// The key just made: shown only now.
    created: Option<String>,
    confirm_revoke: Option<(i64, String)>,
    started: bool,
    /// The computer where agents are being turned on from here, and the answer.
    switching: Option<(i64, Receiver<Result<String, String>>)>,
    /// Saving the key here, forgetting it, adding it to Claude Code.
    local_job: Option<Receiver<Result<String, String>>>,
    /// What the last action said.
    notice: Option<(Tone, String)>,
    /// The start of the secret of the key saved on this computer.
    saved_here: Option<String>,
}

fn load(ctx: &egui::Context, revoke: Option<i64>) -> Receiver<Load> {
    spawn(ctx, move || async move {
        let s = Session::load().ok_or_else(|| t!("not signed in", "você não entrou em um servidor").to_string())?;
        let api = s.api().map_err(|e| format!("{e:#}"))?;
        if let Some(id) = revoke {
            api.revoke_agent_key(id).await.map_err(|e| format!("{e:#}"))?;
        }
        let (keys, machines, groups, profiles) =
            tokio::join!(api.agent_keys(), api.machines(), api.groups(), api.profiles());
        let keys = keys.map_err(|e| {
            let e = format!("{e:#}");
            if e.contains("404") || e.contains("Not Found") {
                t!(
                    "This server does not know AI agents yet: it must be updated first.",
                    "Este servidor ainda não conhece agentes de IA: ele precisa ser atualizado antes."
                )
                .to_string()
            } else {
                e
            }
        })?;
        let mut machines = machines.map_err(|e| format!("{e:#}"))?;
        machines.retain(|m| m.can_access);
        machines.sort_by_key(|m| m.name.to_lowercase());
        // Only the groups one is in count on a key (an admin sees the others too).
        let mut groups = groups.unwrap_or_default();
        groups.retain(|g| g.my_role.is_some());
        groups.sort_by_key(|g| g.name.to_lowercase());
        // From a server before profiles: the built-in ones.
        let profiles = profiles.ok().filter(|p| !p.is_empty()).unwrap_or_else(Profile::builtins);
        Ok(Loaded { keys, machines, groups, profiles })
    })
}

/// Whoever uses the panel may turn agents on for `m` on the server.
fn manages(m: &Machine) -> bool {
    m.can_manage || m.is_owner
}

/// How far a computer of a key is from letting its agents in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readiness {
    Ready,
    /// The key's owner no longer reaches it.
    NoAccess,
    /// Agents are off for it on the server; `manage`: the user may turn them on.
    OffOnServer {
        manage: bool,
    },
    /// Its rdesk does not know agents.
    Outdated,
    /// The computer itself refuses them; `from_here`: the user may turn them on there now.
    OffThere {
        from_here: bool,
        online: bool,
    },
}

fn readiness(m: Option<&Machine>) -> Readiness {
    let Some(m) = m else { return Readiness::NoAccess };
    if m.agent_profile == 0 {
        Readiness::OffOnServer { manage: manages(m) }
    } else if !m.agents_known {
        Readiness::Outdated
    } else if m.agent_cap.is_none() {
        Readiness::OffThere { from_here: m.online && crate::agents::may_switch(m), online: m.online }
    } else {
        Readiness::Ready
    }
}

/// The program MCP clients start: this app's own executable.
fn exe() -> String {
    std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "rdesk".into())
}

/// `s` inside double quotes, for JSON and TOML.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The command and file that give the key to an agent on another computer.
fn setup_text(key: &str) -> (String, String) {
    let exe = exe();
    let quoted_exe = if exe.contains(' ') { format!("\"{exe}\"") } else { exe.clone() };
    let add = format!("claude mcp add rdesk --transport stdio --env RDESK_AGENT_KEY={key} -- {quoted_exe} mcp");
    let json = format!(
        "{{\n  \"mcpServers\": {{\n    \"rdesk\": {{\n      \"command\": {},\n      \"args\": [\"mcp\"],\n      \
         \"env\": {{ \"RDESK_AGENT_KEY\": \"${{RDESK_AGENT_KEY}}\" }}\n    }}\n  }}\n}}",
        quoted(&exe)
    );
    (add, json)
}

/// Any MCP client's settings on this computer, the key saved here: JSON (Claude Desktop,
/// Cursor, Gemini, a project's .mcp.json…) and TOML (Codex).
fn local_setup_text(exe: &str) -> (String, String) {
    let json = format!(
        "{{\n  \"mcpServers\": {{\n    \"rdesk\": {{\n      \"command\": {},\n      \"args\": [\"mcp\"]\n    }}\n  }}\n}}",
        quoted(exe)
    );
    let toml = format!("[mcp_servers.rdesk]\ncommand = {}\nargs = [\"mcp\"]", quoted(exe));
    (json, toml)
}

fn key_path() -> Result<PathBuf, String> {
    config::config_path(config::AGENT_KEY_FILE).map_err(|e| format!("{e:#}"))
}

/// The start of the secret of the key saved here (as the server shows its keys).
fn saved_prefix() -> Option<String> {
    let text = std::fs::read_to_string(key_path().ok()?).ok()?;
    let (_, secret) = rdesk_proto::api::parse_agent_key(text.trim())?;
    Some(secret.chars().take(6).collect())
}

fn save_here(key: &str) -> Result<String, String> {
    let path = key_path()?;
    config::write_private(&path, key.trim().as_bytes()).map_err(|e| format!("{e:#}"))?;
    Ok(t!("Saved on this computer: rdesk mcp uses it here.", "Guardada neste computador: o rdesk mcp a usa aqui.")
        .into())
}

fn forget_here() -> Result<String, String> {
    match std::fs::remove_file(key_path()?) {
        Ok(()) => Ok(t!("This computer no longer keeps the key.", "Este computador não guarda mais a chave.").into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// Claude Code on this computer, if it is installed.
fn find_claude() -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] };
    let mut dirs: Vec<PathBuf> =
        std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    // Its own installer's folder, which an app started before it may not have in its PATH.
    if let Some(home) = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) {
        dirs.push(PathBuf::from(home).join(".local").join("bin"));
    }
    dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

/// Add `rdesk mcp` to Claude Code for every project of this user (replacing an earlier one).
async fn add_to_claude(claude: PathBuf) -> Result<String, String> {
    let run = |args: Vec<String>| {
        let claude = claude.clone();
        async move {
            let out = rdesk_common::command(&claude).args(&args).output().await.map_err(|e| e.to_string())?;
            let text = String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr })
                .trim()
                .to_string();
            if out.status.success() { Ok(()) } else { Err(text) }
        }
    };
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // An earlier one (another key, an older place): replaced.
    let _ = run(words(&["mcp", "remove", "rdesk", "--scope", "user"])).await;
    let mut add = words(&["mcp", "add", "rdesk", "--scope", "user", "--"]);
    add.extend([exe(), "mcp".into()]);
    run(add).await.map_err(|e| tf!("Claude Code: {e}", "Claude Code: {e}"))?;
    Ok(t!(
        "Added to Claude Code, for all your projects. Its sessions open from now on see rdesk (or /mcp → Reconnect in \
         an open one).",
        "Adicionado ao Claude Code, para todos os seus projetos. As sessões dele abertas a partir de agora veem o \
         rdesk (ou /mcp → Reconnect em uma já aberta)."
    )
    .into())
}

/// Turn agents on on `m` from here, then wait for the server to hear it from the computer.
async fn turn_on_there(m: Machine) -> Result<String, String> {
    let s = Session::load().ok_or_else(|| t!("not signed in", "você não entrou em um servidor").to_string())?;
    crate::agents::allow_agents(&s, &m, true).await.map_err(|e| tf!("{}: {e:#}", "{}: {e:#}", m.name))?;
    if let Ok(api) = s.api() {
        for _ in 0..20 {
            let seen = api.machines().await.ok().and_then(|l| l.into_iter().find(|x| x.id == m.id));
            if seen.is_some_and(|x| x.agent_cap.is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    Ok(tf!("AI agents are on on {}.", "Agentes de IA ligados em {}.", m.name))
}

impl AgentKeysPanel {
    pub(super) fn new() -> Self {
        Self {
            keys: None,
            job: None,
            form: None,
            create_job: None,
            created: None,
            confirm_revoke: None,
            started: false,
            switching: None,
            local_job: None,
            notice: None,
            saved_here: None,
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if !self.started {
            self.started = true;
            self.saved_here = saved_prefix();
            self.job = Some(load(ctx, None));
        }
        if let Some(rx) = &self.job
            && let Ok(r) = rx.try_recv()
        {
            self.job = None;
            self.keys = Some(r);
        }
        if let Some(rx) = &self.create_job
            && let Ok(r) = rx.try_recv()
        {
            self.create_job = None;
            match r {
                Ok(saved) => {
                    if let Some(k) = saved.created {
                        self.created = Some(k);
                    }
                    self.notice = (!saved.notes.is_empty()).then(|| (Tone::Warning, saved.notes.join("\n")));
                    self.form = None;
                    self.job = Some(load(ctx, None));
                }
                Err(e) => {
                    if let Some(f) = &mut self.form {
                        f.error = Some(e);
                    }
                }
            }
        }
        if let Some((_, rx)) = &self.switching
            && let Ok(r) = rx.try_recv()
        {
            self.switching = None;
            self.notice = Some(match r {
                Ok(t) => (Tone::Success, t),
                Err(e) => (Tone::Danger, e),
            });
            self.job = Some(load(ctx, None));
        }
        if let Some(rx) = &self.local_job
            && let Ok(r) = rx.try_recv()
        {
            self.local_job = None;
            self.saved_here = saved_prefix();
            self.notice = match r {
                Ok(t) if t.is_empty() => None,
                Ok(t) => Some((Tone::Success, t)),
                Err(e) => Some((Tone::Danger, e)),
            };
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        if let Some(k) = self.created.clone() {
            match created_box(ui, &k, self.saved_here.as_deref(), self.local_job.is_some()) {
                Some(LocalAction::Save) => {
                    self.local_job = Some(spawn(&ctx, move || async move { save_here(&k) }));
                }
                Some(LocalAction::Close) => self.created = None,
                _ => {}
            }
            ui.add_space(space::M);
        }
        if let Some((tone, text)) = self.notice.clone()
            && ui::banner(ui, tone, &text, Some(t!("OK", "OK")))
        {
            self.notice = None;
        }
        if let Some(prefix) = self.saved_here.clone() {
            let name = match &self.keys {
                Some(Ok(l)) => l.keys.iter().find(|k| k.prefix == prefix).map(|k| k.name.clone()),
                _ => None,
            };
            match here_card(ui, &prefix, name.as_deref(), self.local_job.is_some()) {
                Some(LocalAction::Forget) => self.local_job = Some(spawn(&ctx, || async { forget_here() })),
                Some(LocalAction::Claude(path)) => self.local_job = Some(spawn(&ctx, || add_to_claude(path))),
                _ => {}
            }
            ui.add_space(space::M);
        }
        ui::row(
            ui,
            |ui| ui::section(ui, t!("Agent keys", "Chaves de agente")),
            |ui| {
                let can = matches!(self.keys, Some(Ok(_)));
                if self.form.is_none()
                    && can
                    && ui::secondary(ui, ui::with_icon(icons::PLUS, t!("New key…", "Nova chave…"))).clicked()
                {
                    self.created = None;
                    self.form = Some(Form {
                        editing: None,
                        name: String::new(),
                        days: 30,
                        machines: BTreeSet::new(),
                        groups: BTreeSet::new(),
                        profile: PROFILE_TERMINAL,
                        error: None,
                    });
                }
                if self.job.is_some() {
                    ui.spinner();
                }
            },
        );
        ui.add_space(space::XS);
        let (machines, groups, profiles) = match &self.keys {
            Some(Ok(l)) => (l.machines.clone(), l.groups.clone(), l.profiles.clone()),
            _ => (Vec::new(), Vec::new(), Profile::builtins()),
        };
        let busy = self.create_job.is_some();
        if let Some(f) = &mut self.form {
            match form_ui(ui, f, &machines, &groups, &profiles, busy) {
                Some(true) => {
                    let chosen: Vec<i64> = f.machines.iter().copied().collect();
                    let groups: Vec<i64> = f.groups.iter().copied().collect();
                    let (editing, name, days, profile) = (f.editing, f.name.trim().to_string(), f.days, f.profile);
                    // Where saving turns agents on: computers the user manages, agents off.
                    let turn_on: Vec<(i64, String)> = machines
                        .iter()
                        .filter(|m| manages(m) && m.agent_profile == 0)
                        .map(|m| (m.id, m.name.clone()))
                        .collect();
                    f.error = None;
                    self.notice = None;
                    self.create_job = Some(spawn(&ctx, move || async move {
                        let s = Session::load()
                            .ok_or_else(|| t!("not signed in", "você não entrou em um servidor").to_string())?;
                        let api = s.api().map_err(|e| format!("{e:#}"))?;
                        let (key, created) = match editing {
                            Some(id) => {
                                let k = api
                                    .update_agent_key(id, &EditAgentKey { machines: chosen, groups })
                                    .await
                                    .map_err(|e| format!("{e:#}"))?;
                                (k, None)
                            }
                            None => {
                                let c = api
                                    .create_agent_key_checked(&NewAgentKey {
                                        name,
                                        machines: chosen,
                                        expires_in_days: days,
                                        groups,
                                    })
                                    .await
                                    .map_err(|e| format!("{e:#}"))?;
                                (c.info, Some(c.key))
                            }
                        };
                        // The key's computers that the user manages, agents on there too.
                        let covered: Vec<i64> = key.machines.iter().chain(&key.via_groups).map(|m| m.id).collect();
                        let change = UpdateMachine { agent_profile: Some(profile), ..Default::default() };
                        let mut notes = Vec::new();
                        for (id, name) in turn_on.into_iter().filter(|(id, _)| covered.contains(id)) {
                            if let Err(e) = api.update_machine(id, &change).await {
                                notes.push(tf!(
                                    "{name}: AI agents could not be turned on ({e:#})",
                                    "{name}: não foi possível ligar os agentes de IA ({e:#})"
                                ));
                            }
                        }
                        Ok(Saved { created, notes })
                    }));
                }
                Some(false) => self.form = None,
                None => {}
            }
            ui.add_space(space::M);
        }
        let switching = self.switching.as_ref().map(|(id, _)| *id);
        match &self.keys {
            None => ui::busy(ui, t!("Loading the keys…", "Carregando as chaves…")),
            Some(Err(e)) => {
                if ui::banner(ui, Tone::Danger, e, Some(t!("Try again", "Tentar de novo"))) {
                    self.job = Some(load(&ctx, None));
                }
            }
            Some(Ok(l)) if l.keys.is_empty() => {
                ui::caption(ui, t!("No keys yet.", "Nenhuma chave ainda."));
            }
            Some(Ok(l)) => {
                let can_act = self.job.is_none() && self.form.is_none() && switching.is_none();
                let mut act = None;
                rows_card(ui, &l.keys, |ui, k| {
                    if let Some(a) = key_row(ui, k, can_act) {
                        act = Some((a, k.clone()));
                    }
                    if !k.revoked
                        && k.expires_at > now()
                        && let Some(a) = reach_ui(ui, k, &l.machines, can_act, switching)
                    {
                        act = Some((a, k.clone()));
                    }
                });
                match act {
                    Some((RowAction::Revoke, k)) => self.confirm_revoke = Some((k.id, k.name.clone())),
                    Some((RowAction::Edit, k)) => {
                        // What one can no longer give (access lost, group left) is not kept: the
                        // server would refuse it.
                        let reach: BTreeSet<i64> = l.machines.iter().map(|m| m.id).collect();
                        let member: BTreeSet<i64> = l.groups.iter().map(|g| g.id).collect();
                        self.created = None;
                        self.form = Some(Form {
                            editing: Some(k.id),
                            name: k.name.clone(),
                            days: 0,
                            machines: k.machines.iter().map(|m| m.id).filter(|id| reach.contains(id)).collect(),
                            groups: k.groups.iter().map(|g| g.id).filter(|id| member.contains(id)).collect(),
                            profile: PROFILE_TERMINAL,
                            error: None,
                        });
                    }
                    Some((RowAction::TurnOn(id), _)) => {
                        if let Some(m) = l.machines.iter().find(|m| m.id == id).cloned() {
                            self.notice = None;
                            self.switching = Some((id, spawn(&ctx, move || turn_on_there(m))));
                        }
                    }
                    None => {}
                }
            }
        }
        if let Some((id, name)) = self.confirm_revoke.clone() {
            match ui::confirm(
                &ctx,
                "revoke-agent-key",
                &tf!("Revoke the agent key {}?", "Revogar a chave de agente {}?", name),
                t!(
                    "Agents using it lose access at once, and their sessions end.",
                    "Os agentes que a usam perdem o acesso na hora, e as sessões deles terminam."
                ),
                t!("Revoke", "Revogar"),
                true,
            ) {
                Some(true) => {
                    self.confirm_revoke = None;
                    self.job = Some(load(&ctx, Some(id)));
                }
                Some(false) => self.confirm_revoke = None,
                None => {}
            }
        }
    }
}

/// Put `id` in or out of `set` as `on` says.
fn toggle(set: &mut BTreeSet<i64>, id: i64, on: bool) {
    if on {
        set.insert(id);
    } else {
        set.remove(&id);
    }
}

/// A computer in the form: what saving the key does there, or what it still needs.
fn form_badge(ui: &mut Ui, m: &Machine) {
    let (text, tone) = match readiness(Some(m)) {
        Readiness::Ready => (t!("ready", "pronto"), Tone::Success),
        Readiness::OffOnServer { manage: true } => (t!("turned on when saved", "liga ao salvar"), Tone::Accent),
        Readiness::OffOnServer { manage: false } => {
            (t!("its manager must allow agents", "quem o gerencia precisa permitir"), Tone::Warning)
        }
        Readiness::Outdated => (t!("must be updated", "precisa ser atualizado"), Tone::Warning),
        Readiness::OffThere { .. } => (t!("turn on there too", "ligar nele também"), Tone::Warning),
        Readiness::NoAccess => return,
    };
    ui::badge(ui, text, tone);
}

/// The new-key form, or a key's computers and groups. `Some(true)`: save; `Some(false)`:
/// cancel.
fn form_ui(
    ui: &mut Ui,
    f: &mut Form,
    machines: &[Machine],
    groups: &[Group],
    profiles: &[Profile],
    busy: bool,
) -> Option<bool> {
    let mut out = None;
    let p = ui::pal(ui);
    let label = |ui: &mut Ui, text: &str| {
        ui.label(RichText::new(text).size(size::SMALL).color(p.muted));
    };
    ui::card(ui, |ui| {
        if f.editing.is_some() {
            ui::section(ui, &tf!("Agent key {}", "Chave de agente {}", f.name));
            ui::caption(
                ui,
                t!(
                    "The key stays the same. Where it no longer reaches, its agents' sessions end.",
                    "A chave continua a mesma. Onde ela deixar de alcançar, as sessões dos agentes terminam."
                ),
            );
        } else {
            ui::section(ui, t!("New agent key", "Nova chave de agente"));
            ui.add_space(space::XS);
            label(
                ui,
                t!("Name (shown at the computer and in the logs)", "Nome (aparece no computador e nos registros)"),
            );
            ui.add(
                egui::TextEdit::singleline(&mut f.name)
                    .hint_text(t!("e.g. Claude Code tests", "ex.: testes do Claude Code"))
                    .desired_width(ui.available_width().min(360.0))
                    .margin(Margin::symmetric(8, 6)),
            );
            ui.add_space(space::XS);
            label(ui, t!("Valid for", "Válida por"));
            ui.add(egui::DragValue::new(&mut f.days).range(1..=AGENT_KEY_MAX_DAYS).suffix(t!(" day(s)", " dia(s)")));
        }
        ui.add_space(space::XS);
        label(ui, t!("Computers it may reach", "Computadores que ela pode acessar"));
        if machines.is_empty() {
            ui::caption(ui, t!("You reach no computer yet.", "Você ainda não acessa nenhum computador."));
        }
        for m in machines {
            let mut on = f.machines.contains(&m.id);
            ui::row(
                ui,
                |ui| {
                    if ui.checkbox(&mut on, "").changed() {
                        toggle(&mut f.machines, m.id, on);
                    }
                    ui::truncate(ui, &m.name);
                },
                |ui| form_badge(ui, m),
            );
        }
        if !groups.is_empty() {
            ui.add_space(space::XS);
            label(
                ui,
                t!(
                    "Groups: every computer shared with the group, now or later, while you are a member",
                    "Grupos: todo computador compartilhado com o grupo, agora ou depois, enquanto você for membro"
                ),
            );
            for g in groups {
                let mut on = f.groups.contains(&g.id);
                ui::row(
                    ui,
                    |ui| {
                        if ui.checkbox(&mut on, "").changed() {
                            toggle(&mut f.groups, g.id, on);
                        }
                        ui::truncate(ui, &g.name);
                    },
                    |ui| {
                        ui::badge(ui, &tf!("{} computer(s)", "{} computador(es)", g.machine_count), Tone::Neutral);
                    },
                );
            }
        }
        // The profile, where saving turns agents on (a group may bring such computers too).
        let turns_on = !f.groups.is_empty()
            || machines.iter().any(|m| f.machines.contains(&m.id) && manages(m) && m.agent_profile == 0);
        if turns_on {
            ui.add_space(space::S);
            ui.horizontal_wrapped(|ui| {
                ui.label(t!(
                    "On your computers where agents are off, turn them on with",
                    "Nos seus computadores onde os agentes estão desligados, ligar com"
                ));
                agent_profile_menu(ui, "agent-key-profile", profiles, &mut f.profile);
            });
            ui::caption(
                ui,
                t!(
                    "Where they are on already, their profile stays (Manage access). On someone else's computer, \
                     whoever manages it turns them on.",
                    "Onde já estão ligados, o perfil continua o mesmo (Gerenciar acesso). No computador de outra \
                     pessoa, quem o gerencia liga."
                ),
            );
        }
        ui::caption(
            ui,
            t!(
                "After saving, the key shows what each computer still needs, with a button where you can do it \
                 from here.",
                "Depois de salvar, a chave mostra o que ainda falta em cada computador, com um botão onde dá para \
                 fazer daqui."
            ),
        );
        if let Some(e) = &f.error {
            ui.add_space(space::S);
            ui::banner(ui, Tone::Danger, e, None);
        }
        ui.add_space(space::S);
        ui.horizontal_wrapped(|ui| {
            let chosen = !f.machines.is_empty() || !f.groups.is_empty();
            let ok = !busy && !f.name.trim().is_empty() && chosen;
            let text = if f.editing.is_some() { t!("Save", "Salvar") } else { t!("Create key", "Criar chave") };
            let create = ui.add_enabled(
                ok,
                egui::Button::new(RichText::new(text).color(p.on_accent).strong())
                    .fill(p.accent)
                    .stroke(Stroke::NONE)
                    .min_size(Vec2::new(0.0, 32.0)),
            );
            if create.clicked() {
                out = Some(true);
            }
            if ui::ghost(ui, t!("Cancel", "Cancelar")).clicked() {
                out = Some(false);
            }
            if busy {
                ui.spinner();
            }
        });
    });
    out
}

enum RowAction {
    Edit,
    Revoke,
    /// Turn agents on on this computer, from here.
    TurnOn(i64),
}

/// What a key reaches, in a few words: its computers, its groups and how many computers they
/// bring now.
fn reach_text(k: &AgentKey) -> String {
    let mut parts: Vec<String> = k.machines.iter().map(|m| m.name.clone()).collect();
    for g in &k.groups {
        parts.push(tf!("group {}", "grupo {}", g.name));
    }
    let mut out = parts.join(", ");
    if !k.groups.is_empty() {
        out.push_str(&tf!(" (+{} through groups)", " (+{} pelos grupos)", k.via_groups.len()));
    }
    out
}

/// One key: name, what it reaches, expiry and use, Edit and Revoke.
fn key_row(ui: &mut Ui, k: &AgentKey, can_act: bool) -> Option<RowAction> {
    let p = ui::pal(ui);
    let mut action = None;
    let live = !k.revoked && k.expires_at > now();
    ui::row(
        ui,
        |ui| {
            ui.label(RichText::new(icons::KEY).size(size::ICON + 2.0).color(if live { p.accent } else { p.muted }));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui::truncate(ui, RichText::new(&k.name).strong());
                let used = match k.last_used {
                    Some(_) => t!("used", "usada"),
                    None => t!("never used", "nunca usada"),
                };
                ui::truncate(
                    ui,
                    RichText::new(format!("{}… · {} · {used}", k.prefix, reach_text(k)))
                        .size(size::SMALL)
                        .color(p.muted),
                );
            });
        },
        |ui| {
            if live
                && ui
                    .add_enabled(can_act, egui::Button::new(t!("Revoke", "Revogar")).min_size(Vec2::new(0.0, 32.0)))
                    .clicked()
            {
                action = Some(RowAction::Revoke);
            }
            // Older servers cannot change a key's computers.
            if live
                && k.editable
                && ui
                    .add_enabled(can_act, egui::Button::new(t!("Edit…", "Editar…")).min_size(Vec2::new(0.0, 32.0)))
                    .clicked()
            {
                action = Some(RowAction::Edit);
            }
            if k.revoked {
                ui::badge(ui, t!("revoked", "revogada"), Tone::Neutral);
            } else if !live {
                ui::badge(ui, t!("expired", "expirada"), Tone::Neutral);
            } else {
                ui::badge(
                    ui,
                    &tf!("{} day(s) left", "{} dia(s) restante(s)", (k.expires_at - now() + 86_399) / 86_400),
                    Tone::Success,
                );
            }
        },
    );
    action
}

/// Under a key: where its agents get in now, and what each other computer still needs.
fn reach_ui(
    ui: &mut Ui,
    k: &AgentKey,
    machines: &[Machine],
    can_act: bool,
    switching: Option<i64>,
) -> Option<RowAction> {
    let p = ui::pal(ui);
    let mut action = None;
    let covered: Vec<&MachineRef> = k.machines.iter().chain(&k.via_groups).collect();
    let state = |r: &MachineRef| readiness(machines.iter().find(|m| m.id == r.id));
    let ready: Vec<&str> = covered.iter().filter(|r| state(r) == Readiness::Ready).map(|r| r.name.as_str()).collect();
    if !ready.is_empty() {
        ui::caption(ui, &tf!("Agents get in now: {}", "Agentes entram agora em: {}", ready.join(", ")));
    }
    for r in covered.iter().filter(|r| state(r) != Readiness::Ready) {
        let st = state(r);
        let why = match st {
            Readiness::NoAccess => t!("you no longer reach it", "você não o acessa mais"),
            Readiness::OffOnServer { manage: true } => t!("agents are off for it", "agentes desligados para ele"),
            Readiness::OffOnServer { manage: false } => t!(
                "whoever manages it must allow AI agents (Manage access)",
                "quem o gerencia precisa permitir agentes de IA (Gerenciar acesso)"
            ),
            Readiness::Outdated => t!("its rdesk must be updated", "o rdesk dele precisa ser atualizado"),
            Readiness::OffThere { from_here: true, .. } => {
                t!("the computer itself still refuses agents", "o próprio computador ainda recusa agentes")
            }
            Readiness::OffThere { online: false, .. } => t!(
                "the computer itself refuses agents, and it is offline",
                "o próprio computador recusa agentes, e está desligado"
            ),
            Readiness::OffThere { .. } => t!(
                "the computer itself refuses agents: turn them on there (This computer → Security)",
                "o próprio computador recusa agentes: ligue-os lá (Este computador → Segurança)"
            ),
            Readiness::Ready => continue,
        };
        ui::row(
            ui,
            |ui| {
                ui.label(RichText::new(icons::WARNING).size(size::SMALL).color(p.warning));
                ui::truncate(ui, RichText::new(format!("{} — {why}", r.name)).size(size::SMALL).color(p.muted));
            },
            |ui| match st {
                Readiness::OffThere { from_here: true, .. } if switching == Some(r.id) => {
                    ui.spinner();
                    ui::caption(ui, t!("asking it…", "pedindo a ele…"));
                }
                Readiness::OffThere { from_here: true, .. } => {
                    if ui
                        .add_enabled(can_act, egui::Button::new(t!("Turn on there", "Ligar nele")))
                        .on_hover_text(t!(
                            "A short session to it turns agents on in its own settings, as you could there by hand. \
                             It shows there, and asks the person there first if it always does.",
                            "Uma sessão curta liga os agentes nas configurações dele, como você poderia fazer lá à \
                             mão. Ela aparece lá, e pergunta antes à pessoa lá se ele sempre pergunta."
                        ))
                        .clicked()
                    {
                        action = Some(RowAction::TurnOn(r.id));
                    }
                }
                // Saving the key (its form) turns agents on, with the profile chosen there.
                Readiness::OffOnServer { manage: true }
                    if k.editable && ui.add_enabled(can_act, egui::Button::new(t!("Turn on…", "Ligar…"))).clicked() =>
                {
                    action = Some(RowAction::Edit);
                }
                _ => {}
            },
        );
    }
    action
}

enum LocalAction {
    Save,
    Close,
    Forget,
    Claude(PathBuf),
}

/// The key just made, with how to give it to an agent: shown only now.
fn created_box(ui: &mut Ui, key: &str, saved_here: Option<&str>, busy: bool) -> Option<LocalAction> {
    let p = ui::pal(ui);
    let mut action = None;
    let (add, json) = setup_text(key);
    egui::Frame::new()
        .fill(ui::tint(p.success, if p.dark { 30 } else { 20 }))
        .stroke(Stroke::new(1.0, ui::tint(p.success, 120)))
        .corner_radius(CornerRadius::same(ui::RADIUS_CARD))
        .inner_margin(Margin::same(space::M as i8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(icons::CHECK_CIRCLE).size(size::ICON).color(p.success));
                ui.add(
                    egui::Label::new(
                        RichText::new(t!(
                            "New agent key (shown only now, copy it):",
                            "Nova chave de agente (mostrada só agora, copie-a):"
                        ))
                        .strong(),
                    )
                    .wrap(),
                );
            });
            copy_box(ui, key);
            ui::caption(
                ui,
                t!(
                    "Keep it like a password: whoever has it acts as an agent of yours.",
                    "Guarde-a como uma senha: quem a tiver age como um agente seu."
                ),
            );
            ui.add_space(space::XS);
            ui.horizontal_wrapped(|ui| {
                if saved_here.is_some_and(|s| key.contains(&format!(".{s}"))) {
                    ui::badge(ui, t!("saved on this computer", "guardada neste computador"), Tone::Success);
                } else if ui
                    .add_enabled(!busy, egui::Button::new(t!("Use on this computer", "Usar neste computador")))
                    .on_hover_text(t!(
                        "Saves it here, for rdesk mcp: then any AI agent here needs only `rdesk mcp`, no key.",
                        "Guarda-a aqui, para o rdesk mcp: aí qualquer agente de IA aqui precisa só de `rdesk mcp`, \
                         sem chave."
                    ))
                    .clicked()
                {
                    action = Some(LocalAction::Save);
                }
                if ui::ghost(ui, t!("Done", "Concluir")).clicked() {
                    action = Some(LocalAction::Close);
                }
            });
            ui.add_space(space::XS);
            ui.collapsing(t!("For an agent on another computer", "Para um agente em outro computador"), |ui| {
                ui::caption(
                    ui,
                    t!(
                        "Any MCP client (Claude Code, Codex, Cursor, Gemini…) starts rdesk mcp with the key in the \
                         RDESK_AGENT_KEY environment variable (never in a file you share). For example, in a \
                         project's .mcp.json:",
                        "Qualquer cliente MCP (Claude Code, Codex, Cursor, Gemini…) inicia o rdesk mcp com a chave na \
                         variável de ambiente RDESK_AGENT_KEY (nunca em um arquivo que você compartilhe). Por \
                         exemplo, no .mcp.json de um projeto:"
                    ),
                );
                copy_box(ui, &json);
                ui::caption(ui, t!("Or, in Claude Code:", "Ou, no Claude Code:"));
                copy_box(ui, &add);
            });
        });
    action
}

/// The key saved here, and how any MCP client here uses it.
fn here_card(ui: &mut Ui, prefix: &str, name: Option<&str>, busy: bool) -> Option<LocalAction> {
    let mut action = None;
    let exe = exe();
    let (json, toml) = local_setup_text(&exe);
    ui::card(ui, |ui| {
        ui::row(
            ui,
            |ui| {
                ui::section(ui, t!("AI agents on this computer", "Agentes de IA neste computador"));
            },
            |ui| {
                if ui.add_enabled(!busy, egui::Button::new(t!("Forget the key", "Esquecer a chave"))).clicked() {
                    action = Some(LocalAction::Forget);
                }
            },
        );
        let which = match name {
            Some(n) => format!("{n} ({prefix}…)"),
            None => format!("{prefix}…"),
        };
        ui::caption(
            ui,
            &tf!(
                "rdesk mcp uses the agent key {} here: an MCP client needs only to start it, with no key.",
                "O rdesk mcp usa a chave de agente {} aqui: um cliente MCP só precisa iniciá-lo, sem chave.",
                which
            ),
        );
        ui.add_space(space::XS);
        if let Some(claude) = find_claude() {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new(t!("Add to Claude Code", "Adicionar ao Claude Code")))
                    .on_hover_text(t!(
                        "Runs claude mcp add for all your projects (it replaces an earlier rdesk there).",
                        "Roda claude mcp add para todos os seus projetos (substitui um rdesk anterior lá)."
                    ))
                    .clicked()
                {
                    action = Some(LocalAction::Claude(claude));
                }
                if busy {
                    ui.spinner();
                }
            });
        }
        ui.collapsing(t!("Other MCP clients", "Outros clientes MCP"), |ui| {
            ui::caption(
                ui,
                t!(
                    "The command is this app with the argument mcp. Claude Desktop, Cursor, Gemini CLI, a \
                     project's .mcp.json:",
                    "O comando é este app com o argumento mcp. Claude Desktop, Cursor, Gemini CLI, o .mcp.json de \
                     um projeto:"
                ),
            );
            copy_box(ui, &json);
            ui::caption(ui, t!("Codex (~/.codex/config.toml):", "Codex (~/.codex/config.toml):"));
            copy_box(ui, &toml);
        });
    });
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdesk_proto::api::UserRef;

    /// `--env` takes several values, so a server name right after it would be read as one.
    #[test]
    fn setup_command_names_the_server_before_env() {
        let (add, _) = setup_text("rdagent_ab.cd");
        assert!(
            add.starts_with("claude mcp add rdesk --transport stdio --env RDESK_AGENT_KEY=rdagent_ab.cd -- "),
            "{add}"
        );
        assert!(add.ends_with(" mcp"), "{add}");
    }

    /// Valid JSON and TOML whatever the path, and no key in them.
    #[test]
    fn local_settings_parse_and_hold_no_key() {
        let exe = r#"C:\Program Files\rdesk "x"\rdesk.exe"#;
        let (json, toml) = local_setup_text(exe);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["mcpServers"]["rdesk"]["command"], exe);
        assert_eq!(v["mcpServers"]["rdesk"]["args"][0], "mcp");
        let t: toml::Value = toml::from_str(&toml).unwrap();
        assert_eq!(t["mcp_servers"]["rdesk"]["command"].as_str(), Some(exe));
        assert!(!json.contains("RDESK_AGENT_KEY") && !toml.contains("RDESK_AGENT_KEY"));
    }

    fn machine() -> Machine {
        Machine {
            id: 1,
            endpoint_id: String::new(),
            name: "Mac".into(),
            os: "macos".into(),
            owner: UserRef { id: 1, email: String::new(), name: String::new() },
            visibility: Default::default(),
            online: true,
            in_session: false,
            last_seen: None,
            addrs: vec![],
            can_access: true,
            access: rdesk_proto::Access::FULL,
            is_owner: false,
            can_manage: false,
            direct: false,
            version: String::new(),
            ring: Default::default(),
            here: None,
            can_wake: false,
            perms: rdesk_proto::Perms::ALL,
            narrowed: false,
            everyone_profile: 0,
            opens_sessions: true,
            agent_profile: 0,
            agent_cap: None,
            agents_known: true,
        }
    }

    #[test]
    fn each_computer_says_what_it_still_needs() {
        let mut m = machine();
        assert_eq!(readiness(None), Readiness::NoAccess);
        assert_eq!(readiness(Some(&m)), Readiness::OffOnServer { manage: false });
        m.can_manage = true;
        assert_eq!(readiness(Some(&m)), Readiness::OffOnServer { manage: true });
        m.agent_profile = PROFILE_TERMINAL;
        m.agents_known = false;
        assert_eq!(readiness(Some(&m)), Readiness::Outdated);
        m.agents_known = true;
        assert_eq!(readiness(Some(&m)), Readiness::OffThere { from_here: true, online: true });
        // Only with what doing it by hand would take, and while it is online.
        m.perms = rdesk_proto::Perms::TERMINAL;
        assert_eq!(readiness(Some(&m)), Readiness::OffThere { from_here: false, online: true });
        m.perms = rdesk_proto::Perms::ALL;
        m.online = false;
        assert_eq!(readiness(Some(&m)), Readiness::OffThere { from_here: false, online: false });
        m.agent_cap = Some(rdesk_proto::Perms::TERMINAL);
        assert_eq!(readiness(Some(&m)), Readiness::Ready);
    }
}
