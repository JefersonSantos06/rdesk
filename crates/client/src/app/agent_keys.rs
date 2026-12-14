//! Settings → AI agents: the agent keys (made, listed, revoked) with which `rdesk mcp` lets
//! an AI agent act on chosen computers.
//!
//! A key names its computers and expires; it is shown once and the server keeps only its
//! hash. Each computer must also allow agents, on the server (its access dialog) and on the
//! computer itself (This computer → Security).

use std::collections::BTreeSet;
use std::sync::mpsc::Receiver;

use egui::{CornerRadius, Margin, RichText, Stroke, Ui, Vec2};
use rdesk_common::account::Session;
use rdesk_common::{t, tf};
use rdesk_proto::api::{AGENT_KEY_MAX_DAYS, AgentKey, CreatedAgentKey, Machine, NewAgentKey};

use super::account::{now, rows_card, spawn};
use super::add_computer::copy_box;
use crate::ui::{self, Tone, icons, size, space};

/// The user's agent keys, and the computers they may reach (to choose from).
type Load = Result<(Vec<AgentKey>, Vec<Machine>), String>;

struct Form {
    name: String,
    days: u32,
    machines: BTreeSet<i64>,
    error: Option<String>,
}

pub(super) struct AgentKeysPanel {
    keys: Option<Load>,
    job: Option<Receiver<Load>>,
    form: Option<Form>,
    create_job: Option<Receiver<Result<CreatedAgentKey, String>>>,
    /// The key just made: shown only now.
    created: Option<String>,
    confirm_revoke: Option<(i64, String)>,
    started: bool,
}

fn load(ctx: &egui::Context, revoke: Option<i64>) -> Receiver<Load> {
    spawn(ctx, move || async move {
        let s = Session::load().ok_or_else(|| t!("not signed in", "você não entrou em um servidor").to_string())?;
        let api = s.api().map_err(|e| format!("{e:#}"))?;
        if let Some(id) = revoke {
            api.revoke_agent_key(id).await.map_err(|e| format!("{e:#}"))?;
        }
        let (keys, machines) = tokio::join!(api.agent_keys(), api.machines());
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
        Ok((keys, machines))
    })
}

/// The command and file that give the key to an agent.
fn setup_text(key: &str) -> (String, String) {
    let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "rdesk".into());
    let quoted = if exe.contains(' ') { format!("\"{exe}\"") } else { exe.clone() };
    let add = format!("claude mcp add --transport stdio --env RDESK_AGENT_KEY={key} rdesk -- {quoted} mcp");
    let command = exe.replace('\\', "\\\\").replace('"', "\\\"");
    let json = format!(
        "{{\n  \"mcpServers\": {{\n    \"rdesk\": {{\n      \"command\": \"{command}\",\n      \"args\": [\"mcp\"],\n      \
         \"env\": {{ \"RDESK_AGENT_KEY\": \"${{RDESK_AGENT_KEY}}\" }}\n    }}\n  }}\n}}"
    );
    (add, json)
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
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if !self.started {
            self.started = true;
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
                Ok(c) => {
                    self.created = Some(c.key);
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
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        if let Some(k) = &self.created {
            created_box(ui, k);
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
                    self.form = Some(Form { name: String::new(), days: 30, machines: BTreeSet::new(), error: None });
                }
                if self.job.is_some() {
                    ui.spinner();
                }
            },
        );
        ui.add_space(space::XS);
        let machines = match &self.keys {
            Some(Ok((_, m))) => m.clone(),
            _ => Vec::new(),
        };
        let busy = self.create_job.is_some();
        if let Some(f) = &mut self.form {
            match form_ui(ui, f, &machines, busy) {
                Some(true) => {
                    let req = NewAgentKey {
                        name: f.name.trim().to_string(),
                        machines: f.machines.iter().copied().collect(),
                        expires_in_days: f.days,
                    };
                    f.error = None;
                    self.create_job = Some(spawn(&ctx, move || async move {
                        let s = Session::load()
                            .ok_or_else(|| t!("not signed in", "você não entrou em um servidor").to_string())?;
                        let api = s.api().map_err(|e| format!("{e:#}"))?;
                        api.create_agent_key(&req).await.map_err(|e| format!("{e:#}"))
                    }));
                }
                Some(false) => self.form = None,
                None => {}
            }
            ui.add_space(space::M);
        }
        match &self.keys {
            None => ui::busy(ui, t!("Loading the keys…", "Carregando as chaves…")),
            Some(Err(e)) => {
                if ui::banner(ui, Tone::Danger, e, Some(t!("Try again", "Tentar de novo"))) {
                    self.job = Some(load(&ctx, None));
                }
            }
            Some(Ok((keys, _))) if keys.is_empty() => {
                ui::caption(ui, t!("No keys yet.", "Nenhuma chave ainda."));
            }
            Some(Ok((keys, _))) => {
                let can_revoke = self.job.is_none();
                rows_card(ui, keys, |ui, k| {
                    if let Some(r) = key_row(ui, k, can_revoke) {
                        self.confirm_revoke = Some(r);
                    }
                });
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

/// The new-key form. `Some(true)`: create; `Some(false)`: cancel.
fn form_ui(ui: &mut Ui, f: &mut Form, machines: &[Machine], busy: bool) -> Option<bool> {
    let mut out = None;
    let p = ui::pal(ui);
    let label = |ui: &mut Ui, text: &str| {
        ui.label(RichText::new(text).size(size::SMALL).color(p.muted));
    };
    ui::card(ui, |ui| {
        ui::section(ui, t!("New agent key", "Nova chave de agente"));
        ui.add_space(space::XS);
        label(ui, t!("Name (shown at the computer and in the logs)", "Nome (aparece no computador e nos registros)"));
        ui.add(
            egui::TextEdit::singleline(&mut f.name)
                .hint_text(t!("e.g. Claude Code tests", "ex.: testes do Claude Code"))
                .desired_width(ui.available_width().min(360.0))
                .margin(Margin::symmetric(8, 6)),
        );
        ui.add_space(space::XS);
        label(ui, t!("Valid for", "Válida por"));
        ui.add(egui::DragValue::new(&mut f.days).range(1..=AGENT_KEY_MAX_DAYS).suffix(t!(" day(s)", " dia(s)")));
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
                        if on {
                            f.machines.insert(m.id);
                        } else {
                            f.machines.remove(&m.id);
                        }
                    }
                    ui::truncate(ui, &m.name);
                },
                |ui| {
                    if m.agent_profile == 0 {
                        ui::badge(ui, t!("agents off", "agentes desligados"), Tone::Neutral);
                    } else if !m.agents_known || m.agent_cap.is_none() {
                        ui::badge(ui, t!("refused by the computer", "recusado pelo computador"), Tone::Warning);
                    } else {
                        ui::badge(ui, t!("agents on", "agentes ligados"), Tone::Success);
                    }
                },
            );
        }
        ui::caption(
            ui,
            t!(
                "Each computer must also allow AI agents: in its Manage access (on the server) and on the \
                 computer itself (This computer → Security).",
                "Cada computador também precisa permitir agentes de IA: em Gerenciar acesso (no servidor) e no \
                 próprio computador (Este computador → Segurança)."
            ),
        );
        if let Some(e) = &f.error {
            ui.add_space(space::S);
            ui::banner(ui, Tone::Danger, e, None);
        }
        ui.add_space(space::S);
        ui.horizontal_wrapped(|ui| {
            let ok = !busy && !f.name.trim().is_empty() && !f.machines.is_empty();
            let create = ui.add_enabled(
                ok,
                egui::Button::new(RichText::new(t!("Create key", "Criar chave")).color(p.on_accent).strong())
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

/// One key: name, computers, expiry and use, and Revoke.
fn key_row(ui: &mut Ui, k: &AgentKey, can_revoke: bool) -> Option<(i64, String)> {
    let p = ui::pal(ui);
    let mut revoke = None;
    let live = !k.revoked && k.expires_at > now();
    ui::row(
        ui,
        |ui| {
            ui.label(RichText::new(icons::KEY).size(size::ICON + 2.0).color(if live { p.accent } else { p.muted }));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui::truncate(ui, RichText::new(&k.name).strong());
                let names: Vec<&str> = k.machines.iter().map(|m| m.name.as_str()).collect();
                let used = match k.last_used {
                    Some(_) => t!("used", "usada"),
                    None => t!("never used", "nunca usada"),
                };
                ui::truncate(
                    ui,
                    RichText::new(format!("{}… · {} · {used}", k.prefix, names.join(", ")))
                        .size(size::SMALL)
                        .color(p.muted),
                );
            });
        },
        |ui| {
            if live
                && ui
                    .add_enabled(can_revoke, egui::Button::new(t!("Revoke", "Revogar")).min_size(Vec2::new(0.0, 32.0)))
                    .clicked()
            {
                revoke = Some((k.id, k.name.clone()));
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
    revoke
}

/// The key just made, with how to give it to an agent: shown only now.
fn created_box(ui: &mut Ui, key: &str) {
    let p = ui::pal(ui);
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
                    "Keep it like a password: whoever has it acts as an agent of yours. Claude Code:",
                    "Guarde-a como uma senha: quem a tiver age como um agente seu. No Claude Code:"
                ),
            );
            copy_box(ui, &add);
            ui::caption(
                ui,
                t!(
                    "Or in a project's .mcp.json, with the key in the RDESK_AGENT_KEY environment variable \
                     (never in the file):",
                    "Ou no .mcp.json de um projeto, com a chave na variável de ambiente RDESK_AGENT_KEY \
                     (nunca no arquivo):"
                ),
            );
            copy_box(ui, &json);
        });
}
