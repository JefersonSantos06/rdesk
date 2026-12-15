//! "Manage access" for one computer: who may reach it, in one place.
//!
//! What the server does with each choice (see `crates/server/src/access.rs`):
//!
//! * **Only me** (`Private`): the owner and the managers. The list of people and groups
//!   stays saved on the server but grants nothing.
//! * **People and groups** (`Shared`): the owner, the managers, and each person and group
//!   in the list with its access profile, for good or until a given time (a member of a group
//!   gets the group's profile; several add up).
//! * **Everyone on the server** (`Everyone`): every account on the server, with the profile
//!   chosen for everyone. The list stays saved but adds nothing.
//!
//! An access profile ([`Profile`]) is what a line grants: the built-in ones (full control,
//! view only, files only, terminal only) and those the server's admins create (any mix of
//! permissions, asking the person at the computer first, only at some hours). Servers before
//! profiles know the built-in ones only, and shares that do not end.
//!
//! Managers (chosen by the owner only) always have full control, whatever the choice, and
//! may manage the computer too. Saving sends only what changed: the list (`set_shares`),
//! the choice and everyone's profile (`update_machine`), the managers (`set_managers`).

use std::sync::mpsc::Receiver;

use egui::{RichText, Ui};
use rdesk_common::account::{Api, Session};
use rdesk_common::i18n::{ends_label, hours_label, perms_list, profile_name};
use rdesk_common::{t, tf};
use rdesk_proto::api::{
    GroupRef, Machine, PROFILE_CONTROL, PROFILE_TERMINAL, Profile, SetShares, ShareRole, ShareSpec, ShareTo, Shares,
    UpdateMachine, UserRef, Visibility,
};

use super::account::spawn;
use crate::ui::{self, icons, pal, size, space};

/// Everyone, every group, the profiles, the current list, and (for the owner) the managers.
type Loaded = (Vec<UserRef>, Vec<GroupRef>, Vec<Profile>, Shares, Option<Vec<UserRef>>);
type Load = Result<Loaded, String>;

/// What a line grants: an access profile, for good or until a time.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Grant {
    profile: i64,
    until: Option<i64>,
}

impl Grant {
    const CONTROL: Grant = Grant { profile: PROFILE_CONTROL, until: None };
}

struct Person {
    user: UserRef,
    grant: Grant,
    /// A manager (the owner chooses them): full control, and may manage it.
    manage: bool,
    /// In the list on the server already (a manager keeps that line as it was).
    listed: bool,
}

struct GroupLine {
    group: GroupRef,
    grant: Grant,
}

/// What was on the server when the dialog opened, to send only what changed.
#[derive(Default)]
struct Original {
    lines: Vec<ShareSpec>,
    managers: Vec<i64>,
}

pub(super) struct AccessDialog {
    machine: Machine,
    mode: Visibility,
    /// The profile everyone gets with [`Visibility::Everyone`].
    everyone_profile: i64,
    /// What AI agents get here (0: they are not allowed).
    agent_profile: i64,
    people: Vec<Person>,
    groups: Vec<GroupLine>,
    everyone: Vec<UserRef>,
    all_groups: Vec<GroupRef>,
    profiles: Vec<Profile>,
    /// The server knows profiles beyond the built-in ones, shares that end and everyone's
    /// profile.
    detailed: bool,
    original: Original,
    /// `None` while loading.
    loaded: Option<Result<(), String>>,
    job: Option<Receiver<Load>>,
    query: String,
    /// The user editing (not offered in the list).
    me: Option<i64>,
}

/// The calls that save the dialog.
pub(super) struct Plan {
    id: i64,
    name: String,
    visibility: Option<Visibility>,
    everyone_profile: Option<i64>,
    agent_profile: Option<i64>,
    shares: Option<SetShares>,
    managers: Option<Vec<i64>>,
}

impl Plan {
    pub(super) fn is_empty(&self) -> bool {
        self.visibility.is_none()
            && self.everyone_profile.is_none()
            && self.agent_profile.is_none()
            && self.shares.is_none()
            && self.managers.is_none()
    }

    /// Run the calls. The list goes first and the choice after it, so nobody is let in by a
    /// choice before the list it refers to is right.
    pub(super) async fn apply(self, api: Api) -> anyhow::Result<String> {
        if let Some(s) = &self.shares {
            api.set_shares(self.id, s).await?;
        }
        if self.visibility.is_some() || self.everyone_profile.is_some() || self.agent_profile.is_some() {
            let change = UpdateMachine {
                name: None,
                visibility: self.visibility,
                everyone_profile: self.everyone_profile,
                agent_profile: self.agent_profile,
                ..Default::default()
            };
            let m = api.update_machine(self.id, &change).await?;
            if let Some(a) = self.agent_profile
                && m.agent_profile != a
            {
                anyhow::bail!(t!(
                    "The server does not know AI agents yet: update the server first.",
                    "O servidor ainda não conhece agentes de IA: atualize o servidor antes."
                ));
            }
        }
        if let Some(m) = self.managers {
            api.set_managers(self.id, m).await?;
        }
        let name = self.name;
        Ok(tf!("Saved who can reach {name}.", "Salvo quem acessa {name}."))
    }
}

pub(super) enum Outcome {
    Open,
    Closed,
    Save(Plan),
}

fn sorted<T: Ord + Clone>(v: &[T]) -> Vec<T> {
    let mut v = v.to_vec();
    v.sort();
    v
}

fn lines_sorted(v: &[ShareSpec]) -> Vec<(bool, i64, i64, Option<i64>)> {
    sorted(&v.iter().map(|l| (l.group, l.id, l.profile, l.until)).collect::<Vec<_>>())
}

/// What a person is called in a line.
pub(super) fn person_label(u: &UserRef) -> &str {
    if u.name.trim().is_empty() { &u.email } else { &u.name }
}

/// What the three choices mean, for people.
pub(super) fn mode_label(v: Visibility) -> &'static str {
    match v {
        Visibility::Private => t!("Only me", "Só eu"),
        Visibility::Shared => t!("People and groups", "Pessoas e grupos"),
        Visibility::Everyone => t!("Everyone on the server", "Todos do servidor"),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// What a share line grants, short: "view only", "Suporte · ends in 3 days".
pub(super) fn line_label(l: &rdesk_proto::api::ShareLine) -> String {
    let name = match rdesk_proto::api::builtin_role(l.profile) {
        Some(r) => rdesk_common::i18n::role_label(r).to_string(),
        None => l.profile_name.clone(),
    };
    match l.until {
        Some(u) => format!("{name} · {}", ends_label(u, now())),
        None => name,
    }
}

/// What a profile allows, as a hover text: its permissions, asking, hours.
pub(super) fn profile_details(p: &Profile) -> String {
    let mut s = perms_list(p.perms);
    if p.ask {
        s.push_str(t!(
            "\nAsks the person at the computer first (nobody there: no session).",
            "\nPergunta antes a quem está no computador (ninguém lá: sem sessão)."
        ));
    }
    if let Some(h) = &p.hours {
        s.push_str(&tf!("\nOnly {}", "\nSó {}", hours_label(h)));
    }
    s
}

impl AccessDialog {
    /// Opened: everyone, the groups, the profiles, the current list and the managers load in
    /// the background.
    pub(super) fn new(ctx: &egui::Context, m: &Machine) -> Self {
        let mut d = Self::empty(m);
        if let Some(s) = Session::load() {
            d.me = Some(s.user.id);
            let (id, owner, scope) = (m.id, m.is_owner, super::presence::view_scope(m));
            d.job = Some(spawn(ctx, move || async move {
                let api = super::presence::api(&s, scope).await.map_err(|e| format!("{e:#}"))?;
                let f = async {
                    let users = api.directory().await?;
                    let groups = api.all_groups().await?;
                    let profiles = api.profiles().await?;
                    let shares = api.shares(id).await?;
                    let managers = if owner { Some(api.managers(id).await?.users) } else { None };
                    anyhow::Ok((users, groups, profiles, shares, managers))
                };
                f.await.map_err(|e| format!("{e:#}"))
            }));
        } else {
            d.loaded = Some(Err(t!("Not signed in.", "Você não entrou em um servidor.").into()));
        }
        d
    }

    fn empty(m: &Machine) -> Self {
        Self {
            machine: m.clone(),
            mode: m.visibility,
            everyone_profile: m.everyone_profile,
            agent_profile: m.agent_profile,
            people: Vec::new(),
            groups: Vec::new(),
            everyone: Vec::new(),
            all_groups: Vec::new(),
            profiles: Profile::builtins(),
            detailed: false,
            original: Original::default(),
            loaded: None,
            job: None,
            query: String::new(),
            me: None,
        }
    }

    pub(super) fn machine_id(&self) -> i64 {
        self.machine.id
    }

    pub(super) fn machine(&self) -> &Machine {
        &self.machine
    }

    fn take(&mut self, (users, groups, profiles, shares, managers): Loaded) {
        self.detailed = shares.lines.is_some();
        // From a server before profiles: the roles are the built-in profiles.
        let lines = shares.lines.unwrap_or_else(|| {
            let line = |to, r: ShareRole| rdesk_proto::api::ShareLine {
                to,
                profile: r.profile(),
                until: None,
                profile_name: r.label().into(),
            };
            let users = shares.users.iter().map(|(u, r)| line(ShareTo::User(u.clone()), *r));
            users.chain(shares.groups.iter().map(|(g, r)| line(ShareTo::Group(g.clone()), *r))).collect()
        });
        self.original = Original {
            lines: lines
                .iter()
                .map(|l| match &l.to {
                    ShareTo::User(u) => ShareSpec { id: u.id, group: false, profile: l.profile, until: l.until },
                    ShareTo::Group(g) => ShareSpec { id: g.id, group: true, profile: l.profile, until: l.until },
                })
                .collect(),
            managers: managers.iter().flatten().map(|u| u.id).collect(),
        };
        self.people.clear();
        self.groups.clear();
        for l in lines {
            let grant = Grant { profile: l.profile, until: l.until };
            match l.to {
                ShareTo::User(user) => self.people.push(Person { user, grant, manage: false, listed: true }),
                ShareTo::Group(group) => self.groups.push(GroupLine { group, grant }),
            }
        }
        for u in managers.into_iter().flatten() {
            match self.people.iter_mut().find(|p| p.user.id == u.id) {
                Some(p) => p.manage = true,
                None => self.people.push(Person { user: u, grant: Grant::CONTROL, manage: true, listed: false }),
            }
        }
        self.everyone = users;
        self.all_groups = groups;
        self.profiles = profiles;
        self.loaded = Some(Ok(()));
    }

    fn profile(&self, id: i64) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// The calls to make (only what changed).
    fn plan(&self) -> Plan {
        let mut lines: Vec<ShareSpec> = self
            .people
            .iter()
            .filter(|p| !p.manage || p.listed)
            .map(|p| {
                // A manager's own line stays as it was (they have full control anyway).
                let kept = self.original.lines.iter().find(|l| !l.group && l.id == p.user.id).copied();
                match kept {
                    Some(l) if p.manage => l,
                    _ => ShareSpec { id: p.user.id, group: false, profile: p.grant.profile, until: p.grant.until },
                }
            })
            .collect();
        lines.extend(self.groups.iter().map(|g| ShareSpec {
            id: g.group.id,
            group: true,
            profile: g.grant.profile,
            until: g.grant.until,
        }));
        let shares_changed = lines_sorted(&lines) != lines_sorted(&self.original.lines);
        let managers: Vec<i64> = self.people.iter().filter(|p| p.manage).map(|p| p.user.id).collect();
        let managers_changed = self.machine.is_owner && sorted(&managers) != sorted(&self.original.managers);
        let role_of = |id: i64| self.profile(id).map_or(ShareRole::View, |p| ShareRole::closest(p.perms));
        Plan {
            id: self.machine.id,
            name: self.machine.name.clone(),
            visibility: (self.mode != self.machine.visibility).then_some(self.mode),
            everyone_profile: (self.detailed && self.everyone_profile != self.machine.everyone_profile)
                .then_some(self.everyone_profile),
            agent_profile: (self.agent_profile != self.machine.agent_profile).then_some(self.agent_profile),
            shares: shares_changed.then(|| SetShares::from_specs(lines, role_of)),
            managers: managers_changed.then_some(managers),
        }
    }

    fn poll(&mut self) {
        if let Some(rx) = &self.job
            && let Ok(r) = rx.try_recv()
        {
            self.job = None;
            match r {
                Ok(data) => self.take(data),
                Err(e) => self.loaded = Some(Err(e)),
            }
        }
    }
}

/// The dialog, one frame.
pub(super) fn show(ctx: &egui::Context, d: &mut AccessDialog) -> Outcome {
    d.poll();
    let title = tf!("Manage access · {}", "Gerenciar acesso · {}", d.machine.name);
    let ready = matches!(d.loaded, Some(Ok(())));
    let r = ui::dialog_with_footer(ctx, "computers-access", &title, 640.0, |ui| body(ui, d), |ui| footer(ui, ready));
    match r.inner.1 {
        Some(true) => {
            let plan = d.plan();
            if plan.is_empty() { Outcome::Closed } else { Outcome::Save(plan) }
        }
        Some(false) => Outcome::Closed,
        None if r.closed => Outcome::Closed,
        None => Outcome::Open,
    }
}

/// Save and Cancel (or Close while it cannot be edited). `Some(true)`: save.
fn footer(ui: &mut Ui, ready: bool) -> Option<bool> {
    if !ready {
        return close_only(ui);
    }
    match ui::dialog_buttons(ui, t!("Save", "Salvar"), false, &[t!("Cancel", "Cancelar")]) {
        Some(ui::DialogButton::Primary) => Some(true),
        Some(ui::DialogButton::Other(_)) => Some(false),
        None => None,
    }
}

fn body(ui: &mut Ui, d: &mut AccessDialog) {
    match &d.loaded {
        None => {
            ui::busy(ui, t!("Loading who can reach it…", "Carregando quem acessa…"));
            return;
        }
        Some(Err(e)) => {
            let e = e.clone();
            ui::banner(
                ui,
                ui::Tone::Danger,
                &tf!("Cannot load the access list: {e}", "Não foi possível carregar a lista de acesso: {e}"),
                None,
            );
            return;
        }
        Some(Ok(())) => {}
    }
    ui::caption(ui, t!("Who can see and reach this computer", "Quem pode ver e acessar este computador"));
    ui.add_space(space::XS);
    segmented(
        ui,
        &mut d.mode,
        &[
            (Visibility::Private, mode_label(Visibility::Private)),
            (Visibility::Shared, mode_label(Visibility::Shared)),
            (Visibility::Everyone, mode_label(Visibility::Everyone)),
        ],
    );
    ui.add_space(space::S);
    let owner_email = d.machine.owner.email.clone();
    let everyone_gets = d.profile(d.everyone_profile).map(profile_name).unwrap_or_default().to_lowercase();
    let explain = match d.mode {
        Visibility::Private if d.machine.is_owner && d.people.iter().any(|p| p.manage) => {
            t!("Only you and its managers can see and reach it.", "Só você e os gestores podem vê-lo e acessá-lo.")
                .to_string()
        }
        Visibility::Private if d.machine.is_owner => {
            t!("Only you can see and reach it.", "Só você pode vê-lo e acessá-lo.").to_string()
        }
        Visibility::Private => tf!(
            "Only its owner ({owner_email}) and its managers can see and reach it.",
            "Só o dono ({owner_email}) e os gestores podem vê-lo e acessá-lo."
        ),
        Visibility::Shared => t!(
            "You and the people and groups below, each with the access profile chosen. Members of a group \
             get the group's profile; when someone has several, they add up.",
            "Você e as pessoas e grupos abaixo, cada um com o perfil de acesso escolhido. Quem está num \
             grupo recebe o perfil do grupo; quem tem vários soma todos."
        )
        .to_string(),
        Visibility::Everyone => tf!(
            "Everyone with an account on this server can see it, with this access: {everyone_gets}.",
            "Todas as pessoas com conta neste servidor podem vê-lo, com este acesso: {everyone_gets}."
        ),
    };
    ui::paragraph(ui, &explain);
    if d.mode == Visibility::Everyone && d.detailed {
        ui.add_space(space::XS);
        ui.horizontal(|ui| {
            ui.label(t!("Everyone gets", "Todos recebem"));
            let mut g = Grant { profile: d.everyone_profile, until: None };
            profile_menu(ui, "everyone", &d.profiles, &mut g, false, None);
            d.everyone_profile = g.profile;
        });
    }
    let narrows = (d.mode == Visibility::Private && d.machine.visibility != Visibility::Private)
        || (d.mode == Visibility::Shared && d.machine.visibility == Visibility::Everyone);
    if narrows {
        ui.add_space(space::XS);
        ui::banner(
            ui,
            ui::Tone::Warning,
            t!(
                "Whoever reaches it now and is not covered by this choice loses access when you save.",
                "Quem acessa agora e não fica coberto por esta escolha perde o acesso ao salvar."
            ),
            None,
        );
    }
    ui.add_space(space::S);
    if d.mode == Visibility::Shared {
        shared_ui(ui, d);
    } else {
        others_ui(ui, d);
    }
    if d.machine.is_owner || d.machine.can_manage {
        ui.add_space(space::M);
        agents_ui(ui, d);
    }
}

/// "AI agents (MCP)": off by default; on, the profile agent keys get here.
fn agents_ui(ui: &mut Ui, d: &mut AccessDialog) {
    ui::section(ui, t!("AI agents (MCP)", "Agentes de IA (MCP)"));
    ui.add_space(space::XS);
    let mut on = d.agent_profile != 0;
    if ui.checkbox(&mut on, t!("Allow AI agents (MCP)", "Permitir agentes de IA (MCP)")).changed() {
        // Least privilege first: the terminal only, until someone chooses more.
        d.agent_profile = if on { PROFILE_TERMINAL } else { 0 };
    }
    if !on {
        ui::caption(
            ui,
            t!(
                "Off: no AI agent reaches this computer, whatever agent keys say.",
                "Desligado: nenhum agente de IA acessa este computador, digam o que disserem as chaves de agente."
            ),
        );
        return;
    }
    ui.horizontal(|ui| {
        ui.label(t!("Agents get", "Agentes recebem"));
        agent_profile_menu(ui, "agents", &d.profiles, &mut d.agent_profile);
    });
    ui::caption(
        ui,
        t!(
            "An agent key made by someone who may reach it gets this here, never more than that person has, and \
             never the clipboard, sound, restart, lock or an administrator terminal. Each session and action is \
             logged, and shown at the computer.",
            "Uma chave de agente criada por quem pode acessá-lo recebe isto aqui, nunca mais do que essa pessoa \
             tem, e nunca a área de transferência, o som, reiniciar, bloquear ou um terminal de administrador. \
             Cada sessão e ação fica registrada, e aparece no computador."
        ),
    );
    ui.add_space(space::XS);
    let m = &d.machine;
    if !m.agents_known {
        ui::banner(
            ui,
            ui::Tone::Warning,
            t!(
                "Its rdesk does not know AI agents yet (it refuses them): update it.",
                "O rdesk dele ainda não conhece agentes de IA (ele os recusa): atualize-o."
            ),
            None,
        );
    } else {
        match m.agent_cap {
            None => {
                ui::banner(
                    ui,
                    ui::Tone::Warning,
                    t!(
                        "The computer itself refuses agents now: allow them on it, in This computer → Security.",
                        "O próprio computador recusa agentes agora: permita-os nele, em Este computador → Segurança."
                    ),
                    None,
                );
            }
            Some(cap) => {
                ui::caption(
                    ui,
                    &tf!(
                        "Its own setting lets agents do at most: {}.",
                        "A configuração dele deixa agentes fazerem no máximo: {}.",
                        perms_list(cap)
                    ),
                );
            }
        }
    }
}

/// With Only me or Everyone: who else keeps access, and that the list waits.
fn others_ui(ui: &mut Ui, d: &AccessDialog) {
    let managers: Vec<String> = d.people.iter().filter(|p| p.manage).map(|p| p.user.email.clone()).collect();
    if !managers.is_empty() {
        ui::caption(
            ui,
            &tf!(
                "Managers also keep full control: {}. Change them under People and groups.",
                "Os gestores também mantêm controle total: {}. Mude-os em Pessoas e grupos.",
                managers.join(", ")
            ),
        );
    }
    let listed = d.people.iter().filter(|p| !p.manage).count() + d.groups.len();
    if listed > 0 {
        ui::caption(
            ui,
            &tf!(
                "The list of {listed} person(s) and group(s) stays saved, but only counts with People and groups.",
                "A lista de {listed} pessoa(s) e grupo(s) fica guardada, mas só vale com Pessoas e grupos."
            ),
        );
    }
}

fn close_only(ui: &mut Ui) -> Option<bool> {
    ui.add_space(space::S);
    let mut out = None;
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if ui::secondary(ui, t!("Close", "Fechar")).clicked() {
            out = Some(false);
        }
    });
    out
}

/// The list, and the field to add to it.
fn shared_ui(ui: &mut Ui, d: &mut AccessDialog) {
    let resp = ui::search(
        ui,
        &mut d.query,
        t!("Add a person or group: name or e-mail", "Adicionar pessoa ou grupo: nome ou e-mail"),
    );
    let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
    let q = d.query.trim().to_lowercase();
    if !q.is_empty() {
        let me = d.me;
        let groups: Vec<GroupRef> = d
            .all_groups
            .iter()
            .filter(|g| g.name.to_lowercase().contains(&q) && !d.groups.iter().any(|l| l.group.id == g.id))
            .take(4)
            .cloned()
            .collect();
        let people: Vec<UserRef> = d
            .everyone
            .iter()
            .filter(|u| {
                (u.email.to_lowercase().contains(&q) || u.name.to_lowercase().contains(&q))
                    && u.id != d.machine.owner.id
                    && Some(u.id) != me
                    && !d.people.iter().any(|p| p.user.id == u.id)
            })
            .take(6)
            .cloned()
            .collect();
        let mut add_group = None;
        let mut add_person = None;
        if enter {
            add_group = groups.first().cloned();
            if add_group.is_none() {
                add_person = people.first().cloned();
            }
        }
        egui::Frame::new()
            .stroke(egui::Stroke::new(1.0, pal(ui).border))
            .corner_radius(egui::CornerRadius::same(ui::RADIUS))
            .inner_margin(egui::Margin::same(space::XS as i8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                if groups.is_empty() && people.is_empty() {
                    ui::caption(ui, &tf!("Nobody called “{}”.", "Ninguém chamado “{}”.", d.query.trim()));
                }
                for g in &groups {
                    if suggestion(ui, icons::USERS_THREE, &g.name, t!("group", "grupo")).clicked() {
                        add_group = Some(g.clone());
                    }
                }
                for u in &people {
                    let sub = if u.name.trim().is_empty() { String::new() } else { u.email.clone() };
                    if suggestion(ui, icons::USER, person_label(u), &sub).clicked() {
                        add_person = Some(u.clone());
                    }
                }
            });
        if let Some(g) = add_group {
            d.groups.push(GroupLine { group: g, grant: Grant::CONTROL });
            d.query.clear();
        } else if let Some(u) = add_person {
            d.people.push(Person { user: u, grant: Grant::CONTROL, manage: false, listed: false });
            d.query.clear();
        }
        if enter {
            resp.request_focus();
        }
    }
    ui.add_space(space::S);

    // The owner first: always there.
    entry_frame(ui, |ui| {
        ui::row(
            ui,
            |ui| {
                ui::avatar(ui, &d.machine.owner.email, 28.0);
                two_lines(ui, &d.machine.owner);
            },
            |ui| {
                ui::badge(ui, t!("owner · full control", "dono · controle total"), ui::Tone::Neutral);
            },
        );
    });
    let (profiles, detailed) = (&d.profiles, d.detailed);
    let mut remove_group = None;
    for (i, g) in d.groups.iter_mut().enumerate() {
        entry_frame(ui, |ui| {
            ui::row(
                ui,
                |ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(28.0), egui::Sense::hover());
                    ui::paint_centered(ui, rect, icons::USERS_THREE, ui::icon_font(size::ICON + 2.0), pal(ui).muted);
                    ui.vertical(|ui| {
                        ui::truncate(ui, g.group.name.as_str());
                        ui::truncate(ui, ui::muted(t!("group", "grupo")).size(size::SMALL));
                    });
                },
                |ui| {
                    if ui::icon_button(ui, icons::X, &tf!("Remove {}", "Remover {}", g.group.name)).clicked() {
                        remove_group = Some(i);
                    }
                    profile_menu(ui, ("g", g.group.id), profiles, &mut g.grant, detailed, None);
                },
            );
        });
    }
    if let Some(i) = remove_group {
        d.groups.remove(i);
    }
    let owner = d.machine.is_owner;
    let mut remove_person = None;
    for (i, p) in d.people.iter_mut().enumerate() {
        entry_frame(ui, |ui| {
            ui::row(
                ui,
                |ui| {
                    ui::avatar(ui, &p.user.email, 28.0);
                    two_lines(ui, &p.user);
                },
                |ui| {
                    let who = person_label(&p.user).to_string();
                    if ui::icon_button(ui, icons::X, &tf!("Remove {}", "Remover {}", who)).clicked() {
                        remove_person = Some(i);
                    }
                    // Only the owner chooses managers; others see a manager as one, untouched.
                    if !owner && p.manage {
                        ui::badge(ui, t!("manager", "gestor"), ui::Tone::Accent);
                    } else {
                        let manage = owner.then_some(&mut p.manage);
                        profile_menu(ui, ("u", p.user.id), profiles, &mut p.grant, detailed, manage);
                    }
                },
            );
        });
    }
    if let Some(i) = remove_person {
        d.people.remove(i);
    }
    if d.people.is_empty() && d.groups.is_empty() {
        ui.add_space(space::XS);
        ui::caption(
            ui,
            t!("Nobody else yet: add people or groups above.", "Ninguém mais ainda: adicione pessoas ou grupos acima."),
        );
    }
    ui.add_space(space::XS);
    ui::caption(
        ui,
        t!(
            "An access profile says what someone may do there (hover over one to see it). The server's \
             admins create profiles under Administration.",
            "Um perfil de acesso diz o que a pessoa pode fazer ali (passe o mouse sobre um para ver). Os \
             administradores do servidor criam perfis em Administração."
        ),
    );
    if owner {
        ui::caption(
            ui,
            t!(
                "Managers have full control and may share it, rename it, change who sees it and see its history.",
                "Gestores têm controle total e podem compartilhá-lo, renomeá-lo, mudar quem o vê e ver o histórico dele."
            ),
        );
    }
}

/// A person's name and, when it is not the e-mail already, the e-mail under it.
fn two_lines(ui: &mut Ui, u: &UserRef) {
    ui.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui::truncate(ui, person_label(u));
        if !u.name.trim().is_empty() {
            ui::truncate(ui, ui::muted(&u.email).size(size::SMALL));
        }
    });
}

/// One line of the list, at least 44 px tall.
fn entry_frame(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    egui::Frame::new().inner_margin(egui::Margin::symmetric(space::XS as i8, 4)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.set_min_height(40.0);
        add(ui);
    });
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::new(w, 1.0), egui::Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1.0, p.border));
}

/// A clickable suggestion under the field.
fn suggestion(ui: &mut Ui, icon: &str, name: &str, sub: &str) -> egui::Response {
    let p = pal(ui);
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(egui::Vec2::new(w, 36.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(ui::RADIUS), p.hover);
    }
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(space::S, 0.0)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.label(RichText::new(icon).size(size::ICON).color(p.muted));
    let mut job = egui::text::LayoutJob::default();
    job.append(name, 0.0, egui::TextFormat::simple(egui::FontId::proportional(size::BODY), p.text));
    if !sub.is_empty() {
        job.append(sub, space::S, egui::TextFormat::simple(egui::FontId::proportional(size::SMALL), p.muted));
    }
    child.add(egui::Label::new(job).truncate().selectable(false));
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// How long a share may last, for the menu.
const ENDS: [(Option<i64>, &str, &str); 5] = [
    (None, "for good", "sem prazo"),
    (Some(3600), "for 1 hour", "por 1 hora"),
    (Some(86_400), "for 1 day", "por 1 dia"),
    (Some(7 * 86_400), "for 7 days", "por 7 dias"),
    (Some(30 * 86_400), "for 30 days", "por 30 dias"),
];

/// The access profile AI agents get on a computer, as a menu (also in an agent key's form).
pub(super) fn agent_profile_menu(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    profiles: &[Profile],
    profile: &mut i64,
) {
    let mut g = Grant { profile: *profile, until: None };
    profile_menu(ui, salt, profiles, &mut g, false, None);
    *profile = g.profile;
}

/// An access profile (and, with `ends`, how long) as a button sized to its text, with a
/// menu; `manage` adds "can manage" (owner).
fn profile_menu(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    profiles: &[Profile],
    grant: &mut Grant,
    ends: bool,
    manage: Option<&mut bool>,
) {
    let managing = manage.as_ref().is_some_and(|m| **m);
    let current = profiles.iter().find(|p| p.id == grant.profile);
    let mut text = if managing {
        t!("full control, can manage", "controle total e pode gerenciar").to_string()
    } else {
        current.map(profile_name).unwrap_or_else(|| t!("(profile removed)", "(perfil removido)").into())
    };
    if !managing && let Some(u) = grant.until {
        text = format!("{text} · {}", ends_label(u, now()));
    }
    ui.push_id(salt, |ui| {
        let mut manage = manage;
        let r = ui.menu_button(format!("{text}  {}", icons::CARET_DOWN), |ui| {
            for p in profiles {
                let mut label = profile_name(p);
                if p.ask {
                    label.push_str(t!(" · asks first", " · pergunta antes"));
                }
                if p.hours.is_some() {
                    label.push_str(t!(" · some hours", " · em horários"));
                }
                if ui.radio(!managing && grant.profile == p.id, label).on_hover_text(profile_details(p)).clicked() {
                    grant.profile = p.id;
                    if let Some(m) = manage.as_deref_mut() {
                        *m = false;
                    }
                    ui.close();
                }
            }
            if ends && !managing {
                ui.separator();
                ui::caption(ui, t!("How long", "Por quanto tempo"));
                let left = grant.until.map(|u| u - now());
                for (secs, en, pt) in ENDS {
                    let on = match (secs, left) {
                        (None, None) => true,
                        // The choice closest to what is left.
                        (Some(s), Some(l)) => ENDS.iter().filter_map(|e| e.0).min_by_key(|e| (e - l).abs()) == Some(s),
                        _ => false,
                    };
                    if ui.radio(on, rdesk_common::i18n::pick(en, pt)).clicked() {
                        grant.until = secs.map(|s| now() + s);
                        ui.close();
                    }
                }
            }
            if let Some(m) = manage {
                ui.separator();
                if ui
                    .radio(*m, t!("full control, can manage", "controle total e pode gerenciar"))
                    .on_hover_text(t!(
                        "A manager may share it, rename it, change who sees it and see its history.",
                        "Um gestor pode compartilhá-lo, renomeá-lo, mudar quem o vê e ver o histórico dele."
                    ))
                    .clicked()
                {
                    *m = true;
                    ui.close();
                }
            }
        });
        if let Some(p) = current
            && !managing
        {
            r.response.on_hover_text(profile_details(p));
        }
    });
}

/// Buttons side by side, one chosen (they wrap when narrow). Returns `true` when changed.
pub(super) fn segmented<T: PartialEq + Copy>(ui: &mut Ui, current: &mut T, items: &[(T, &str)]) -> bool {
    let p = pal(ui);
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = space::XS;
        for (v, label) in items {
            let on = *current == *v;
            let (fill, stroke, color) = if on {
                (ui::tint(p.accent, if p.dark { 70 } else { 40 }), egui::Stroke::new(1.0, p.accent), p.text)
            } else {
                (egui::Color32::TRANSPARENT, egui::Stroke::new(1.0, p.border), p.muted)
            };
            let text = RichText::new(*label).color(color);
            let resp = ui.add(
                egui::Button::new(if on { text.strong() } else { text })
                    .fill(fill)
                    .stroke(stroke)
                    .min_size(egui::Vec2::new(0.0, 32.0)),
            );
            if resp.clicked() && !on {
                *current = *v;
                changed = true;
            }
        }
    });
    changed
}

/// A profile and how long, chosen in a menu elsewhere (the group page).
pub(super) struct ProfileChoice {
    grant: Grant,
}

impl ProfileChoice {
    pub(super) fn new(profile: i64, until: Option<i64>) -> Self {
        Self { grant: Grant { profile, until } }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, profiles: &[Profile]) {
        profile_menu(ui, salt, profiles, &mut self.grant, true, None);
    }

    pub(super) fn get(&self) -> (i64, Option<i64>) {
        (self.grant.profile, self.grant.until)
    }
}

// ---------------------------------------------------------------------------
// Gallery
// ---------------------------------------------------------------------------

/// A profile like the ones admins create, for samples.
#[cfg(test)]
pub(super) fn sample_profiles() -> Vec<Profile> {
    use rdesk_proto::{Perm, Perms};
    let mut v = Profile::builtins();
    v.push(Profile {
        id: 7,
        name: "Suporte nível 1".into(),
        perms: Perms::of(&[Perm::Screen, Perm::Input, Perm::Clipboard, Perm::Audio]),
        ask: true,
        hours: Some(rdesk_proto::api::Hours { days: 0x1f, from: 8 * 60, to: 18 * 60, utc_offset: -180 }),
        builtin: None,
    });
    v
}

#[cfg(test)]
impl AccessDialog {
    /// A dialog with its data already loaded (no server).
    pub(super) fn sample(m: &Machine, mode: Visibility, query: &str) -> Self {
        let u = |id: i64, email: &str, name: &str| UserRef { id, email: email.into(), name: name.into() };
        let everyone = vec![
            u(1, "jeferson.santos.silva@exemplo.com.br", "Jeferson Santos"),
            u(
                2,
                "ana.beatriz.figueiredo.de.albuquerque@consultoria-exemplo.com.br",
                "Ana Beatriz Figueiredo de Albuquerque",
            ),
            u(3, "carlos@exemplo.com", ""),
            u(4, "mariana.costa@exemplo.com", "Mariana Costa"),
            u(5, "marcos.pereira@exemplo.com", "Marcos Pereira"),
        ];
        let groups = vec![
            GroupRef { id: 10, name: "Suporte técnico do escritório de São Paulo".into() },
            GroupRef { id: 11, name: "Família".into() },
            GroupRef { id: 12, name: "Marketing".into() },
        ];
        let line = |to, profile, until| rdesk_proto::api::ShareLine { to, profile, until, profile_name: String::new() };
        let shares = Shares {
            users: Vec::new(),
            groups: Vec::new(),
            lines: Some(vec![
                line(ShareTo::User(everyone[1].clone()), 2, None),
                line(ShareTo::User(everyone[2].clone()), 3, Some(now() + 3 * 86_400)),
                line(ShareTo::Group(groups[0].clone()), 7, None),
            ]),
        };
        let managers = m.is_owner.then(|| vec![everyone[3].clone()]);
        let mut d = Self::empty(m);
        d.take((everyone, groups, sample_profiles(), shares, managers));
        d.mode = mode;
        d.query = query.into();
        d.me = Some(1);
        d
    }

    pub(super) fn sample_loading(m: &Machine) -> Self {
        Self::empty(m)
    }
}
