//! "Groups": groups of people to share computers with. Anyone can create one and becomes
//! its admin. Each member has group permissions ([`GroupPerms`]): add or remove people,
//! change what other members may do, add or remove computers, rename, delete. Admins have
//! them all (a group keeps at least one); nobody gives more than they have.
//! Each group shows the computers shared with it (to open from there, and, with the
//! permissions, to add or take out), and its members.

use std::sync::mpsc::Receiver;
use std::time::Instant;

use egui::{RichText, Ui};
use rdesk_common::account::{Api, Session};
use rdesk_common::i18n::{ends_label, group_perm_label, group_perms_label, profile_name, role_label};
use rdesk_common::{t, tf};
use rdesk_proto::api::{Group, GroupMachine, GroupShare, Machine, PROFILE_CONTROL, Profile, UserRef, Visibility};
use rdesk_proto::{GroupPerm, GroupPerms};

use super::access::{ProfileChoice, person_label, profile_details};
use super::account::{list_row, menu_item, menu_item_danger, more_menu, rows_card, spawn};
use crate::ui::{self, Tone, icons, size, space};

/// The groups, everyone, the access profiles, and the computers I may see (to add those I
/// manage).
type Loaded = Result<(Vec<Group>, Vec<UserRef>, Vec<Profile>, Vec<Machine>), String>;
type Machines = Result<Vec<GroupMachine>, String>;

/// What a new member may do, as offered when adding them.
const ADD_AS: [GroupPerms; 4] = [GroupPerms::NONE, GroupPerms::PEOPLE, GroupPerms::COMPUTERS, GroupPerms::ALL];

/// Changing what a member may do in the group.
#[derive(Clone, Debug)]
struct RoleEdit {
    gid: i64,
    uid: i64,
    email: String,
    perms: GroupPerms,
}

/// Adding a computer to the group, or changing the group's access to one.
struct MachinePick {
    gid: i64,
    /// The computer (fixed when changing).
    machine: Option<i64>,
    changing: bool,
    choice: ProfileChoice,
    search: String,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// What the selected group shows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Computers,
    Members,
}

/// Something that asks first.
#[derive(Clone, Debug)]
enum Confirm {
    RemoveMember { gid: i64, uid: i64, email: String },
    TakeOut { gid: i64, mid: i64, name: String },
    Leave { gid: i64, name: String },
    Delete { gid: i64, name: String },
}

pub(super) struct GroupsPage {
    data: Option<Loaded>,
    load_job: Option<Receiver<Loaded>>,
    op_job: Option<Receiver<Result<String, String>>>,
    selected: Option<i64>,
    /// Filters the list of groups.
    search: String,
    /// The "New group" dialog (the name typed so far).
    new_group: Option<String>,
    /// Finds a person to add.
    member_search: String,
    /// What a person added now may do in the group.
    new_member_perms: GroupPerms,
    rename: Option<String>,
    confirm: Option<Confirm>,
    role_edit: Option<RoleEdit>,
    machine_pick: Option<MachinePick>,
    /// Who is signed in (their id), and whether they are a system admin.
    me: i64,
    sys_admin: bool,
    pub(super) toast: Option<(String, bool, Instant)>,
    tab: Tab,
    /// The computers of a group (its id), and their loading.
    machines: Option<(i64, Machines)>,
    machines_job: Option<(i64, Receiver<Machines>)>,
    /// Filters a group's computers.
    machine_search: String,
    /// A session the Computers page opens (the computer, terminal only).
    pub(super) open: Option<(Machine, bool)>,
}

impl GroupsPage {
    pub(super) fn new() -> Self {
        Self {
            data: None,
            load_job: None,
            op_job: None,
            selected: None,
            search: String::new(),
            new_group: None,
            member_search: String::new(),
            new_member_perms: GroupPerms::NONE,
            rename: None,
            confirm: None,
            role_edit: None,
            machine_pick: None,
            me: -1,
            sys_admin: false,
            toast: None,
            tab: Tab::Computers,
            machines: None,
            machines_job: None,
            machine_search: String::new(),
            open: None,
        }
    }

    /// The computers shared with group `gid`.
    fn load_machines(&mut self, ctx: &egui::Context, gid: i64) {
        let Some(s) = Session::load() else { return };
        self.machines_job = Some((
            gid,
            spawn(ctx, move || async move {
                let api = s.api().map_err(|e| format!("{e:#}"))?;
                api.group_machines(gid).await.map_err(|e| format!("{e:#}"))
            }),
        ));
    }

    pub(super) fn reload(&mut self, ctx: &egui::Context) {
        let Some(s) = Session::load() else { return };
        self.me = s.user.id;
        self.sys_admin = s.user.is_admin;
        // Back on the page: the computers are read again too.
        self.machines = None;
        self.load_job = Some(spawn(ctx, move || async move {
            let api = s.api().map_err(|e| format!("{e:#}"))?;
            let f = async {
                anyhow::Ok((api.groups().await?, api.directory().await?, api.profiles().await?, api.machines().await?))
            };
            f.await.map_err(|e| format!("{e:#}"))
        }));
    }

    fn run<F, Fut>(&mut self, ctx: &egui::Context, f: F)
    where
        F: FnOnce(Api) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = anyhow::Result<String>>,
    {
        let Some(s) = Session::load() else { return };
        self.op_job = Some(spawn(ctx, move || async move {
            match s.api() {
                Ok(api) => f(api).await.map_err(|e| format!("{e:#}")),
                Err(e) => Err(format!("{e:#}")),
            }
        }));
    }

    pub(super) fn tick(&mut self, ctx: &egui::Context) {
        if let Some((gid, rx)) = &self.machines_job
            && let Ok(r) = rx.try_recv()
        {
            self.machines = Some((*gid, r));
            self.machines_job = None;
        }
        if let Some(rx) = &self.load_job
            && let Ok(r) = rx.try_recv()
        {
            self.load_job = None;
            if let Ok((groups, ..)) = &r
                && self.selected.is_none_or(|s| !groups.iter().any(|g| g.id == s))
            {
                self.selected = groups.first().map(|g| g.id);
            }
            self.data = Some(r);
        }
        if let Some(rx) = &self.op_job
            && let Ok(r) = rx.try_recv()
        {
            self.op_job = None;
            match r {
                Ok(msg) => {
                    self.toast = Some((msg, false, Instant::now()));
                    self.member_search.clear();
                    self.new_group = None;
                    self.role_edit = None;
                    self.machine_pick = None;
                    // The group's computers may have changed.
                    self.machines = None;
                }
                Err(e) => self.toast = Some((e, true, Instant::now())),
            }
            self.reload(ctx);
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        ui::row(
            ui,
            |ui| {
                ui.vertical(|ui| {
                    ui::page_title(
                        ui,
                        t!("Groups", "Grupos"),
                        Some(t!(
                            "People you share computers with, all at once",
                            "Pessoas com quem você compartilha computadores de uma vez"
                        )),
                    );
                });
            },
            |ui| {
                if self.load_job.is_some() || self.op_job.is_some() {
                    ui.spinner();
                }
            },
        );
        ui.add_space(space::M);
        let (groups, people, profiles, mine) = match &self.data {
            None => {
                ui::busy(ui, t!("Loading the groups…", "Carregando os grupos…"));
                return;
            }
            Some(Err(e)) => {
                if ui::banner(ui, Tone::Danger, e, Some(t!("Try again", "Tentar de novo"))) {
                    self.reload(&ctx);
                }
                return;
            }
            Some(Ok((g, p, pr, m))) => (g.clone(), p.clone(), pr.clone(), m.clone()),
        };
        if groups.is_empty() {
            ui::empty_state(
                ui,
                icons::USERS_THREE,
                t!("You are in no group yet", "Você ainda não está em nenhum grupo"),
                t!(
                    "Create a group to share computers with several people at once.",
                    "Crie um grupo para compartilhar computadores com várias pessoas de uma vez."
                ),
            );
            ui.vertical_centered(|ui| {
                if ui::primary(ui, ui::with_icon(icons::PLUS, t!("New group", "Novo grupo"))).clicked() {
                    self.new_group = Some(String::new());
                }
            });
        } else if ui.available_width() >= 700.0 {
            ui.horizontal_top(|ui| {
                let h = ui.available_height();
                ui.vertical(|ui| {
                    ui.set_width(270.0);
                    ui.set_min_height(h);
                    self.list_ui(ui, &groups, None);
                });
                ui.add_space(space::S);
                ui.separator();
                ui.add_space(space::S);
                ui.vertical(|ui| {
                    egui::ScrollArea::vertical().id_salt("group-detail").auto_shrink([false, false]).show(ui, |ui| {
                        self.detail_ui(ui, &groups, &people, &profiles);
                    });
                });
            });
        } else {
            egui::ScrollArea::vertical().id_salt("groups-narrow").auto_shrink([false, false]).show(ui, |ui| {
                self.list_ui(ui, &groups, Some(200.0));
                ui.add_space(space::M);
                ui.separator();
                ui.add_space(space::M);
                self.detail_ui(ui, &groups, &people, &profiles);
            });
        }
        self.dialogs(&ctx, &profiles, &mine, &groups);
    }

    /// The list of groups: "New group", a search, and the groups. `max_h` limits the list
    /// (when the page is narrow and the selected group shows below it).
    fn list_ui(&mut self, ui: &mut Ui, groups: &[Group], max_h: Option<f32>) {
        let p = ui::pal(ui);
        ui.horizontal_wrapped(|ui| {
            if ui::primary(ui, ui::with_icon(icons::PLUS, t!("New group", "Novo grupo"))).clicked() {
                self.new_group = Some(String::new());
            }
        });
        ui.add_space(space::XS);
        if groups.len() > 4 {
            ui::search(ui, &mut self.search, t!("Search groups", "Buscar grupos"));
            ui.add_space(space::XS);
        }
        let q = self.search.trim().to_lowercase();
        let shown: Vec<&Group> = groups.iter().filter(|g| q.is_empty() || g.name.to_lowercase().contains(&q)).collect();
        let mut scroll = egui::ScrollArea::vertical().id_salt("group-list").auto_shrink([false, true]);
        if let Some(h) = max_h {
            scroll = scroll.max_height(h);
        }
        scroll.show(ui, |ui| {
            if shown.is_empty() {
                ui::caption(ui, t!("No group matches.", "Nenhum grupo encontrado."));
            }
            for g in shown {
                let selected = self.selected == Some(g.id);
                let (resp, _) = list_row(ui, 50.0, selected, |ui| {
                    ui::row(
                        ui,
                        |ui| {
                            ui.label(RichText::new(icons::USERS_THREE).size(size::ICON + 2.0).color(p.accent));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui::truncate(ui, RichText::new(&g.name).strong());
                                let what = match g.my_role {
                                    Some(_) => tf!(
                                        "{} member(s) · {} computer(s)",
                                        "{} membro(s) · {} computador(es)",
                                        g.members.len(),
                                        g.machine_count
                                    ),
                                    None => t!("not a member", "não é membro").into(),
                                };
                                ui::truncate(ui, RichText::new(what).size(size::SMALL).color(p.muted));
                            });
                        },
                        |ui| {
                            // The rest shows in the group's header.
                            if g.my_role.is_some() && g.my_perms().is_admin() {
                                ui::badge(ui, &group_perms_label(GroupPerms::ALL), Tone::Accent);
                            }
                        },
                    );
                });
                if resp.clicked() && !selected {
                    self.selected = Some(g.id);
                    self.rename = None;
                    self.member_search.clear();
                    self.machine_search.clear();
                }
            }
        });
    }

    /// The selected group: its name, its computers or its members (adding a person), leaving
    /// and deleting.
    fn detail_ui(&mut self, ui: &mut Ui, groups: &[Group], people: &[UserRef], profiles: &[Profile]) {
        let ctx = ui.ctx().clone();
        let p = ui::pal(ui);
        let Some(g) = groups.iter().find(|g| Some(g.id) == self.selected).cloned() else {
            ui::caption(ui, t!("Select or create a group.", "Escolha ou crie um grupo."));
            return;
        };
        let me = self.me;
        // What I may do here (a system admin: everything, the server says).
        let mine = if self.sys_admin { GroupPerms::ALL } else { g.my_perms() };
        let can = |p: GroupPerm| mine.has(p);
        let busy = self.op_job.is_some() || self.load_job.is_some();

        // ---- the name (renamed in place) ----
        match &mut self.rename {
            Some(name) => {
                let mut save = false;
                let mut cancel = false;
                ui.horizontal_wrapped(|ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(name)
                            .desired_width(ui.available_width().min(320.0))
                            .margin(egui::Margin::symmetric(8, 6)),
                    );
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        save = true;
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                    if ui::primary(ui, t!("Save", "Salvar")).clicked() {
                        save = true;
                    }
                    if ui::ghost(ui, t!("Cancel", "Cancelar")).clicked() {
                        cancel = true;
                    }
                });
                if save && !name.trim().is_empty() {
                    let (id, n) = (g.id, name.trim().to_string());
                    self.rename = None;
                    self.run(&ctx, move |api| async move {
                        Ok(tf!("Renamed to {}.", "Renomeado para {}.", api.rename_group(id, &n).await?.name))
                    });
                } else if cancel {
                    self.rename = None;
                }
            }
            None => {
                ui::row(
                    ui,
                    |ui| {
                        ui::truncate(ui, RichText::new(&g.name).size(size::TITLE - 2.0).strong());
                    },
                    |ui| {
                        if can(GroupPerm::Rename)
                            && ui::icon_button(ui, icons::PENCIL_SIMPLE, t!("Rename", "Renomear")).clicked()
                        {
                            self.rename = Some(g.name.clone());
                        }
                    },
                );
            }
        }
        let role = match g.my_role {
            Some(_) => tf!("you: {}", "você: {}", group_perms_label(g.my_perms())),
            None => t!("you are not a member", "você não é membro").into(),
        };
        ui::caption(
            ui,
            &tf!(
                "{} member(s) · {} computer(s) · {role}",
                "{} membro(s) · {} computador(es) · {role}",
                g.members.len(),
                g.machine_count
            ),
        );
        ui.add_space(space::M);

        // ---- computers | members ----
        let (computers, members) = (
            tf!("Computers ({})", "Computadores ({})", g.machine_count),
            tf!("Members ({})", "Membros ({})", g.members.len()),
        );
        ui::tabs(ui, &mut self.tab, &[(Tab::Computers, computers.as_str()), (Tab::Members, members.as_str())]);
        ui.add_space(space::S);
        if self.tab == Tab::Computers {
            self.computers_ui(ui, &g, mine, profiles);
        } else {
            // ---- members ----
            rows_card(ui, &g.members, |ui, m| {
                ui::row(
                    ui,
                    |ui| {
                        let name = if m.user.name.is_empty() { &m.user.email } else { &m.user.name };
                        ui::avatar(ui, name, 32.0);
                        let first =
                            if m.user.id == me { tf!("{name} · you", "{name} · você") } else { name.clone() };
                        if m.user.name.is_empty() {
                            // One line: centered like the avatar.
                            ui::truncate(ui, first);
                        } else {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                ui::truncate(ui, first);
                                ui::truncate(ui, RichText::new(&m.user.email).size(size::SMALL).color(p.muted));
                            });
                        }
                    },
                    |ui| {
                        // Nobody changes or removes someone who may do more than they may.
                        let theirs = m.perms();
                        let roles = can(GroupPerm::Roles) && mine.covers(theirs);
                        let remove = m.user.id != me && can(GroupPerm::RemoveMembers) && mine.covers(theirs);
                        if roles || remove {
                            ui.add_enabled_ui(!busy, |ui| {
                                more_menu(ui, t!("More", "Mais"), |ui| {
                                    let (gid, uid, email) = (g.id, m.user.id, m.user.email.clone());
                                    if roles
                                        && menu_item(
                                            ui,
                                            icons::CROWN,
                                            t!("What they may do in the group…", "O que pode fazer no grupo…"),
                                        )
                                        .clicked()
                                    {
                                        self.role_edit =
                                            Some(RoleEdit { gid, uid, email: email.clone(), perms: theirs });
                                    }
                                    if remove
                                        && menu_item_danger(
                                            ui,
                                            icons::USER_MINUS,
                                            t!("Remove from the group…", "Remover do grupo…"),
                                        )
                                        .clicked()
                                    {
                                        self.confirm = Some(Confirm::RemoveMember { gid, uid, email });
                                    }
                                });
                            });
                        }
                        let tone = if theirs.is_admin() { Tone::Accent } else { Tone::Neutral };
                        ui::badge(ui, &group_perms_label(theirs), tone);
                    },
                );
            });

            // ---- adding a person ----
            if can(GroupPerm::AddMembers) {
                ui.add_space(space::L);
                ui::section(ui, t!("Add a person", "Adicionar uma pessoa"));
                ui.add_space(space::XS);
                ui::search(ui, &mut self.member_search, t!("Name or e-mail", "Nome ou e-mail"));
                // Giving them group permissions needs changing roles, and having those.
                let offered: Vec<GroupPerms> = ADD_AS
                    .into_iter()
                    .filter(|p| *p == GroupPerms::NONE || (can(GroupPerm::Roles) && mine.covers(*p)))
                    .collect();
                if offered.len() > 1 {
                    ui.horizontal_wrapped(|ui| {
                        ui::caption(ui, t!("Joins as", "Entra como"));
                        for p in offered {
                            if ui::chip(ui, self.new_member_perms == p, &group_perms_label(p)).clicked() {
                                self.new_member_perms = p;
                            }
                        }
                    });
                } else {
                    self.new_member_perms = GroupPerms::NONE;
                }
                let q = self.member_search.trim().to_lowercase();
                if !q.is_empty() {
                    let found: Vec<&UserRef> = people
                        .iter()
                        .filter(|u| !g.members.iter().any(|m| m.user.id == u.id))
                        .filter(|u| u.email.to_lowercase().contains(&q) || u.name.to_lowercase().contains(&q))
                        .take(6)
                        .collect();
                    if found.is_empty() {
                        ui::caption(
                            ui,
                            t!(
                                "Nobody found (only people who can sign in to this server).",
                                "Ninguém encontrado (só pessoas que podem entrar neste servidor)."
                            ),
                        );
                    } else {
                        rows_card(ui, &found, |ui, u| {
                            ui::row(
                                ui,
                                |ui| {
                                    ui::avatar(ui, if u.name.is_empty() { &u.email } else { &u.name }, 28.0);
                                    if u.name.is_empty() {
                                        ui::truncate(ui, &u.email);
                                    } else {
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            ui::truncate(ui, &u.name);
                                            ui::truncate(ui, RichText::new(&u.email).size(size::SMALL).color(p.muted));
                                        });
                                    }
                                },
                                |ui| {
                                    if ui
                                        .add_enabled(
                                            !busy,
                                            egui::Button::new(ui::with_icon(icons::USER_PLUS, t!("Add", "Adicionar")))
                                                .min_size(egui::vec2(0.0, 32.0)),
                                        )
                                        .clicked()
                                    {
                                        let (gid, email) = (g.id, u.email.clone());
                                        let perms = self.new_member_perms;
                                        self.run(&ctx, move |api| async move {
                                            api.add_member(gid, &email, perms).await?;
                                            Ok(tf!("Added {email}.", "{email} adicionado."))
                                        });
                                    }
                                },
                            );
                        });
                    }
                }
            }
        }

        // ---- leaving, deleting ----
        ui.add_space(space::L);
        ui.horizontal_wrapped(|ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if g.my_role.is_some()
                    && ui::secondary(ui, ui::with_icon(icons::SIGN_OUT, t!("Leave the group", "Sair do grupo")))
                        .clicked()
                {
                    self.confirm = Some(Confirm::Leave { gid: g.id, name: g.name.clone() });
                }
                if can(GroupPerm::Delete)
                    && ui::danger(ui, ui::with_icon(icons::TRASH, t!("Delete group…", "Excluir grupo…"))).clicked()
                {
                    self.confirm = Some(Confirm::Delete { gid: g.id, name: g.name.clone() });
                }
            });
        });
    }

    /// The computers shared with the group: whose each is, what the group may do there, and
    /// opening it (through the Computers page, which keeps the session windows). With the
    /// permissions: adding computers one manages, changing the group's access, taking them out.
    fn computers_ui(&mut self, ui: &mut Ui, g: &Group, mine: GroupPerms, profiles: &[Profile]) {
        let ctx = ui.ctx().clone();
        let p = ui::pal(ui);
        let loaded = self.machines.as_ref().filter(|(id, _)| *id == g.id).map(|(_, r)| r.clone());
        let list = match loaded {
            None => {
                if self.machines_job.as_ref().is_none_or(|(id, _)| *id != g.id) {
                    self.load_machines(&ctx, g.id);
                }
                ui::busy(ui, t!("Loading the computers…", "Carregando os computadores…"));
                return;
            }
            Some(Err(e)) => {
                if ui::banner(ui, Tone::Danger, &e, Some(t!("Try again", "Tentar de novo"))) {
                    self.load_machines(&ctx, g.id);
                }
                return;
            }
            Some(Ok(list)) => list,
        };
        let busy = self.op_job.is_some();
        if mine.has(GroupPerm::AddMachines) {
            ui.horizontal_wrapped(|ui| {
                let b = ui::secondary(ui, ui::with_icon(icons::PLUS, t!("Add a computer…", "Adicionar computador…")));
                if b.clicked() && !busy {
                    self.machine_pick = Some(MachinePick {
                        gid: g.id,
                        machine: None,
                        changing: false,
                        choice: ProfileChoice::new(PROFILE_CONTROL, None),
                        search: String::new(),
                    });
                }
            });
            ui.add_space(space::XS);
        }
        if list.is_empty() {
            ui::empty_state(
                ui,
                icons::DESKTOP,
                t!("No computer in this group", "Nenhum computador neste grupo"),
                if mine.has(GroupPerm::AddMachines) {
                    t!(
                        "Add the computers you manage above, or share one from its Manage access.",
                        "Adicione acima os computadores que você gerencia, ou compartilhe um pelo Gerenciar acesso dele."
                    )
                } else {
                    t!(
                        "Share a computer with the group from its Manage access, on the Computers page.",
                        "Compartilhe um computador com o grupo pelo Gerenciar acesso dele, na página Computadores."
                    )
                },
            );
            return;
        }
        let online = list.iter().filter(|m| m.active && m.machine.online).count();
        ui::caption(ui, &tf!("{online} of {} online", "{online} de {} online", list.len()));
        ui.add_space(space::XS);
        if list.len() > 6 {
            ui::search(ui, &mut self.machine_search, t!("Search computers", "Buscar computadores"));
            ui.add_space(space::XS);
        }
        let q = self.machine_search.trim().to_lowercase();
        let shown: Vec<&GroupMachine> = list
            .iter()
            .filter(|m| {
                q.is_empty()
                    || m.machine.name.to_lowercase().contains(&q)
                    || person_label(&m.machine.owner).to_lowercase().contains(&q)
            })
            .collect();
        if shown.is_empty() {
            ui::caption(ui, t!("No computer matches.", "Nenhum computador encontrado."));
            return;
        }
        let mut open = None;
        let mut change = None;
        let mut take_out = None;
        rows_card(ui, &shown, |ui, gm| {
            let m = &gm.machine;
            ui::row(
                ui,
                |ui| {
                    ui::dot(ui, if gm.active && m.online { p.success } else { p.muted }).on_hover_text(if m.online {
                        t!("online", "online")
                    } else {
                        t!("offline", "offline")
                    });
                    ui.label(RichText::new(super::computers::os_icon(&m.os)).size(size::ICON + 2.0).color(p.muted));
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui::truncate(ui, RichText::new(&m.name).strong());
                        let owner = person_label(&m.owner);
                        let what = if !gm.active {
                            t!("private: the group cannot reach it now", "privado: o grupo não acessa agora")
                                .to_string()
                        } else if m.visibility == Visibility::Everyone {
                            tf!("{owner} · everyone on the server", "{owner} · todos do servidor")
                        } else {
                            let profile = profiles.iter().find(|p| p.id == gm.profile);
                            let mut what = match profile {
                                Some(p) => tf!("{owner} · {}", "{owner} · {}", profile_name(p).to_lowercase()),
                                None => tf!("{owner} · {}", "{owner} · {}", role_label(gm.role)),
                            };
                            if let Some(u) = gm.until {
                                what = format!("{what} · {}", ends_label(u, now()));
                            }
                            what
                        };
                        let r = ui::truncate(ui, RichText::new(what).size(size::SMALL).color(p.muted));
                        if let Some(p) = profiles.iter().find(|p| p.id == gm.profile) {
                            r.on_hover_text(profile_details(p));
                        }
                    });
                },
                |ui| {
                    let changes = mine.has(GroupPerm::AddMachines) && m.can_manage;
                    let removes = mine.has(GroupPerm::RemoveMachines) || m.can_manage;
                    if (changes || removes) && !busy {
                        more_menu(ui, t!("More", "Mais"), |ui| {
                            if changes
                                && menu_item(ui, icons::SHIELD_CHECK, t!("Group's access…", "Acesso do grupo…"))
                                    .clicked()
                            {
                                change = Some((m.id, gm.profile, gm.until));
                            }
                            if removes
                                && menu_item_danger(ui, icons::X, t!("Take out of the group", "Tirar do grupo"))
                                    .clicked()
                            {
                                take_out = Some((m.id, m.name.clone()));
                            }
                        });
                    }
                    if m.can_access {
                        let offline = t!("It is offline", "Está offline");
                        if m.access.screen {
                            let b = egui::Button::new(ui::with_icon(icons::PLAY, t!("Connect", "Conectar")))
                                .min_size(egui::vec2(0.0, 30.0));
                            let r = ui.add_enabled(m.online, b);
                            if r.on_disabled_hover_text(offline).clicked() {
                                open = Some((m.clone(), false));
                            }
                        }
                        if m.access.terminal {
                            let b = egui::Button::new(RichText::new(icons::TERMINAL_WINDOW).size(size::ICON + 1.0))
                                .min_size(egui::vec2(30.0, 30.0));
                            let r = ui.add_enabled(m.online, b).on_hover_text(t!("Terminal", "Terminal"));
                            if r.on_disabled_hover_text(offline).clicked() {
                                open = Some((m.clone(), true));
                            }
                        }
                    }
                    if m.in_session {
                        ui::badge(ui, t!("in use", "em uso"), Tone::Warning);
                    }
                    if !gm.active {
                        ui::badge(ui, t!("private", "privado"), Tone::Neutral);
                    }
                },
            );
        });
        if open.is_some() {
            self.open = open;
        }
        if let Some((machine, profile, until)) = change {
            self.machine_pick = Some(MachinePick {
                gid: g.id,
                machine: Some(machine),
                changing: true,
                choice: ProfileChoice::new(if profile > 0 { profile } else { PROFILE_CONTROL }, until),
                search: String::new(),
            });
        }
        if let Some((mid, name)) = take_out {
            self.confirm = Some(Confirm::TakeOut { gid: g.id, mid, name });
        }
    }

    /// "New group", what a member may do, adding a computer, and the questions asked before
    /// removing, leaving or deleting.
    fn dialogs(&mut self, ctx: &egui::Context, profiles: &[Profile], mine: &[Machine], groups: &[Group]) {
        let busy = self.op_job.is_some();
        self.role_dialog(ctx, groups);
        self.machine_dialog(ctx, profiles, mine);
        if let Some(name) = &mut self.new_group {
            let mut create = false;
            let d = ui::dialog_with_footer(
                ctx,
                "new-group",
                t!("New group", "Novo grupo"),
                420.0,
                |ui| {
                    ui::caption(
                        ui,
                        t!(
                            "You become its admin; then add people and share computers with it.",
                            "Você vira admin dele; depois adicione pessoas e compartilhe computadores com ele."
                        ),
                    );
                    ui.add_space(space::XS);
                    let resp = ui.add(
                        egui::TextEdit::singleline(name)
                            .hint_text(t!("Group name", "Nome do grupo"))
                            .desired_width(f32::INFINITY)
                            .margin(egui::Margin::symmetric(8, 6)),
                    );
                    if !resp.has_focus() && name.is_empty() {
                        resp.request_focus();
                    }
                    resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
                },
                |ui| ui::dialog_buttons(ui, t!("Create", "Criar"), false, &[t!("Cancel", "Cancelar")]),
            );
            let (enter, button) = d.inner;
            let button = if enter { Some(ui::DialogButton::Primary) } else { button };
            let name = name.trim().to_string();
            match button {
                Some(ui::DialogButton::Primary) if !name.is_empty() && !busy => create = true,
                Some(ui::DialogButton::Other(_)) => self.new_group = None,
                _ if d.closed => self.new_group = None,
                _ => {}
            }
            if create {
                self.run(ctx, move |api| async move {
                    let g = api.create_group(&name).await?;
                    Ok(tf!("Created {}.", "{} criado.", g.name))
                });
            }
        }
        let Some(c) = self.confirm.clone() else { return };
        let me = self.me;
        let answer = match &c {
            Confirm::RemoveMember { email, .. } => ui::confirm(
                ctx,
                "group-remove-member",
                &tf!("Remove {} from the group?", "Remover {} do grupo?", email),
                t!(
                    "They stop reaching the computers shared with the group. You can add them again.",
                    "A pessoa deixa de acessar os computadores compartilhados com o grupo. Dá para adicioná-la de novo."
                ),
                t!("Remove", "Remover"),
                true,
            ),
            Confirm::TakeOut { name, .. } => ui::confirm(
                ctx,
                "group-take-out",
                &tf!("Take {} out of the group?", "Tirar {} do grupo?", name),
                t!(
                    "The group's members stop reaching it through the group.",
                    "Os membros do grupo deixam de acessá-lo pelo grupo."
                ),
                t!("Take out", "Tirar"),
                true,
            ),
            Confirm::Leave { name, .. } => ui::confirm(
                ctx,
                "group-leave",
                &tf!("Leave {}?", "Sair de {}?", name),
                t!(
                    "You stop reaching the computers shared with the group. An admin of it can add you again.",
                    "Você deixa de acessar os computadores compartilhados com o grupo. Um admin dele pode adicionar você de novo."
                ),
                t!("Leave", "Sair"),
                true,
            ),
            Confirm::Delete { name, .. } => ui::confirm(
                ctx,
                "group-delete",
                &tf!("Delete {}?", "Excluir {}?", name),
                t!(
                    "Computers shared with it stop being shared with its members.",
                    "Os computadores compartilhados com o grupo deixam de estar acessíveis aos membros dele."
                ),
                t!("Delete", "Excluir"),
                true,
            ),
        };
        match answer {
            Some(true) => {
                self.confirm = None;
                match c {
                    Confirm::RemoveMember { gid, uid, email } => self.run(ctx, move |api| async move {
                        api.remove_member(gid, uid).await?;
                        Ok(tf!("Removed {email}.", "{email} removido."))
                    }),
                    Confirm::TakeOut { gid, mid, name } => self.run(ctx, move |api| async move {
                        api.remove_group_machine(gid, mid).await?;
                        Ok(tf!("{name} is out of the group.", "{name} saiu do grupo."))
                    }),
                    Confirm::Leave { gid, .. } => self.run(ctx, move |api| async move {
                        api.remove_member(gid, me).await?;
                        Ok(t!("You left the group.", "Você saiu do grupo.").into())
                    }),
                    Confirm::Delete { gid, name } => self.run(ctx, move |api| async move {
                        api.delete_group(gid).await?;
                        Ok(tf!("Deleted {name}.", "{name} excluído."))
                    }),
                }
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }
}

impl GroupsPage {
    /// What a member may do in the group: each group permission, those one has not oneself
    /// shown but not offered.
    fn role_dialog(&mut self, ctx: &egui::Context, groups: &[Group]) {
        let Some(edit) = &mut self.role_edit else { return };
        let mine = if self.sys_admin {
            GroupPerms::ALL
        } else {
            groups.iter().find(|g| g.id == edit.gid).map_or(GroupPerms::NONE, Group::my_perms)
        };
        let busy = self.op_job.is_some();
        let d = ui::dialog_with_footer(
            ctx,
            "group-role",
            t!("What they may do in the group", "O que pode fazer no grupo"),
            460.0,
            |ui| {
                ui.add(egui::Label::new(RichText::new(&edit.email).strong()).wrap());
                ui::caption(
                    ui,
                    t!(
                        "Every member uses the computers shared with the group. Besides that:",
                        "Todo membro usa os computadores compartilhados com o grupo. Além disso:"
                    ),
                );
                ui.add_space(space::XS);
                ui.horizontal_wrapped(|ui| {
                    for p in ADD_AS {
                        let on = edit.perms == p;
                        if ui.add_enabled(mine.covers(p), egui::Button::selectable(on, group_perms_label(p))).clicked()
                        {
                            edit.perms = p;
                        }
                    }
                });
                ui.add_space(space::S);
                for p in GroupPerm::ALL {
                    let mut on = edit.perms.has(p);
                    let r = ui.add_enabled(mine.has(p), egui::Checkbox::new(&mut on, group_perm_label(p)));
                    if r.changed() {
                        edit.perms.set(p, on);
                    }
                }
                ui.add_space(space::XS);
                ui::caption(
                    ui,
                    t!(
                        "Adding computers: only those one manages. You give only what you may do yourself.",
                        "Adicionar computadores: só os que a pessoa gerencia. Você só dá o que você mesmo pode fazer."
                    ),
                );
            },
            |ui| ui::dialog_buttons(ui, t!("Save", "Salvar"), false, &[t!("Cancel", "Cancelar")]),
        );
        match d.inner.1 {
            Some(ui::DialogButton::Primary) if !busy => {
                let RoleEdit { gid, uid, email, perms } = edit.clone();
                self.run(ctx, move |api| async move {
                    api.set_member_perms(gid, uid, perms).await?;
                    Ok(tf!("Updated {email}.", "{email} atualizado."))
                });
            }
            Some(ui::DialogButton::Other(_)) => self.role_edit = None,
            _ if d.closed => self.role_edit = None,
            _ => {}
        }
    }

    /// Adding a computer one manages to the group (or changing the group's access to it).
    fn machine_dialog(&mut self, ctx: &egui::Context, profiles: &[Profile], mine: &[Machine]) {
        let Some(pick) = &mut self.machine_pick else { return };
        let in_group: Vec<i64> = match &self.machines {
            Some((id, Ok(list))) if *id == pick.gid => list.iter().map(|m| m.machine.id).collect(),
            _ => Vec::new(),
        };
        let busy = self.op_job.is_some();
        let title = if pick.changing {
            let name = mine.iter().find(|m| Some(m.id) == pick.machine).map(|m| m.name.clone()).unwrap_or_default();
            tf!("The group's access to {name}", "Acesso do grupo a {name}")
        } else {
            t!("Add a computer to the group", "Adicionar computador ao grupo").to_string()
        };
        let d = ui::dialog_with_footer(
            ctx,
            "group-machine",
            &title,
            520.0,
            |ui| {
                if !pick.changing {
                    let candidates: Vec<&Machine> =
                        mine.iter().filter(|m| m.can_manage && !in_group.contains(&m.id)).collect();
                    if candidates.is_empty() {
                        ui::caption(
                            ui,
                            t!(
                                "You manage no computer that is not in the group already.",
                                "Você não gerencia nenhum computador que ainda não esteja no grupo."
                            ),
                        );
                        return;
                    }
                    if candidates.len() > 6 {
                        ui::search(ui, &mut pick.search, t!("Search computers", "Buscar computadores"));
                    }
                    let q = pick.search.trim().to_lowercase();
                    egui::ScrollArea::vertical().id_salt("group-machine-pick").max_height(240.0).show(ui, |ui| {
                        for m in candidates.iter().filter(|m| q.is_empty() || m.name.to_lowercase().contains(&q)) {
                            let label = if m.visibility == Visibility::Private {
                                tf!("{} · only me now", "{} · só eu agora", m.name)
                            } else {
                                m.name.clone()
                            };
                            if ui.radio(pick.machine == Some(m.id), label).clicked() {
                                pick.machine = Some(m.id);
                            }
                        }
                    });
                    ui.add_space(space::S);
                }
                ui.horizontal(|ui| {
                    ui.label(t!("The group gets", "O grupo recebe"));
                    pick.choice.show(ui, "group-machine-profile", profiles);
                });
                if !pick.changing
                    && let Some(m) = mine.iter().find(|m| Some(m.id) == pick.machine)
                    && m.visibility == Visibility::Private
                {
                    ui.add_space(space::XS);
                    ui::banner(
                        ui,
                        Tone::Warning,
                        t!(
                            "This computer is private (only me): adding it shares it with people and groups, \
                             including any already on its list.",
                            "Este computador está como “Só eu”: adicioná-lo o compartilha com pessoas e grupos, \
                             incluindo quem já estiver na lista dele."
                        ),
                        None,
                    );
                }
            },
            |ui| {
                let label = if pick.changing { t!("Save", "Salvar") } else { t!("Add", "Adicionar") };
                ui::dialog_buttons(ui, label, false, &[t!("Cancel", "Cancelar")])
            },
        );
        match d.inner.1 {
            Some(ui::DialogButton::Primary) if !busy => {
                if let Some(mid) = pick.machine {
                    let (gid, (profile, until)) = (pick.gid, pick.choice.get());
                    let changing = pick.changing;
                    self.run(ctx, move |api| async move {
                        api.set_group_machine(gid, mid, GroupShare { profile, until }).await?;
                        Ok(if changing {
                            t!("Changed the group's access.", "Acesso do grupo alterado.").into()
                        } else {
                            t!("Added to the group.", "Adicionado ao grupo.").into()
                        })
                    });
                }
            }
            Some(ui::DialogButton::Other(_)) => self.machine_pick = None,
            _ if d.closed => self.machine_pick = None,
            _ => {}
        }
    }
}

#[cfg(test)]
impl GroupsPage {
    /// A page with these groups loaded (no network).
    fn sample(groups: Vec<Group>, people: Vec<UserRef>) -> Self {
        let mut g = Self::new();
        g.me = 1;
        g.selected = groups.first().map(|g| g.id);
        g.machines = g.selected.map(|id| (id, Ok(Self::sample_machines())));
        let mine = Self::sample_machines().into_iter().map(|m| m.machine).collect();
        g.data = Some(Ok((groups, people, super::access::sample_profiles(), mine)));
        g
    }

    /// One of each: full control, view only and in use, offline, terminal only, private (the
    /// group does not reach it now), everyone on the server.
    fn sample_machines() -> Vec<GroupMachine> {
        use super::computers::sample::machine;
        use rdesk_proto::Access;
        use rdesk_proto::api::ShareRole;
        let me = "jeferson.santos.silva@exemplo.com.br";
        let ana = "ana.b@exemplo.com";
        let item = |m: Machine, role: ShareRole, active: bool| GroupMachine {
            machine: m,
            role,
            active,
            profile: if role == ShareRole::View { 7 } else { role.profile() },
            until: (role == ShareRole::Terminal).then_some(now() + 5 * 86_400),
        };
        let mut viewed = machine(
            2,
            "Notebook da Ana Beatriz com um nome de computador muito, muito comprido para caber",
            "macos",
            ana,
            false,
            true,
            true,
        );
        viewed.access = Access::VIEW;
        let mut server = machine(4, "Servidor de arquivos", "linux", me, true, true, false);
        server.access = Access::TERMINAL;
        let mut old = machine(5, "PC antigo do escritório", "windows", me, true, false, false);
        old.visibility = Visibility::Private;
        let mut reception = machine(6, "Mac da recepção", "macos", ana, false, true, false);
        reception.visibility = Visibility::Everyone;
        vec![
            item(machine(1, "PC da sala", "windows", me, true, true, false), ShareRole::Control, true),
            item(viewed, ShareRole::View, true),
            item(machine(3, "Raspberry Pi da oficina", "linux", ana, false, false, false), ShareRole::Control, true),
            item(server, ShareRole::Terminal, true),
            item(old, ShareRole::Control, false),
            item(reception, ShareRole::Control, true),
        ]
    }

    fn sample_people(n: usize) -> Vec<UserRef> {
        let names = [
            ("Jeferson Santos da Silva", "jeferson.santos.silva@exemplo.com.br"),
            ("", "maria.aparecida.de.oliveira.figueiredo@empresa-de-tecnologia.com.br"),
            ("Ana Beatriz", "ana.b@exemplo.com"),
            ("Carlos Eduardo Nascimento Pereira Júnior", "carlos.eduardo.nascimento.pereira.junior@gmail.com"),
            ("Lia", "lia@x.io"),
        ];
        (0..n)
            .map(|i| {
                let (name, email) = names[i % names.len()];
                UserRef {
                    id: i as i64 + 1,
                    name: name.into(),
                    email: if i < names.len() { email.into() } else { format!("{i}.{email}") },
                }
            })
            .collect()
    }

    fn sample_groups() -> Vec<Group> {
        use rdesk_proto::api::{GroupMember, GroupRole};
        let people = Self::sample_people(14);
        let members = |n: usize| -> Vec<GroupMember> {
            people
                .iter()
                .take(n)
                .enumerate()
                .map(|(i, u)| {
                    let perms = match i % 4 {
                        0 => GroupPerms::ALL,
                        1 => GroupPerms::COMPUTERS,
                        _ => GroupPerms::NONE,
                    };
                    GroupMember { user: u.clone(), role: GroupRole::of(perms), group_perms: Some(perms) }
                })
                .collect()
        };
        vec![
            Group {
                id: 1,
                name: "Equipe de suporte técnico do escritório central de São Paulo".into(),
                my_role: Some(GroupRole::Admin),
                my_group_perms: Some(GroupPerms::ALL),
                members: members(12),
                machine_count: 6,
            },
            Group {
                id: 2,
                name: "Família".into(),
                my_role: Some(GroupRole::Member),
                my_group_perms: Some(GroupPerms::COMPUTERS),
                members: members(3),
                machine_count: 2,
            },
            Group {
                id: 3,
                name: "Servidores".into(),
                my_role: None,
                my_group_perms: Some(GroupPerms::ALL),
                members: members(2),
                machine_count: 14,
            },
            Group {
                id: 4,
                name: "Oficina de robótica".into(),
                my_role: Some(GroupRole::Admin),
                my_group_perms: None,
                members: members(5),
                machine_count: 0,
            },
            Group {
                id: 5,
                name: "Estagiários".into(),
                my_role: Some(GroupRole::Member),
                my_group_perms: None,
                members: members(4),
                machine_count: 1,
            },
        ]
    }
}

/// Screens for the ui gallery (see `gallery.rs`): sample data, long texts.
#[cfg(test)]
pub(super) fn gallery() -> Vec<super::gallery::Screen> {
    use super::gallery::{screen, with_sidebar};
    fn page(mut g: GroupsPage) -> impl FnMut(&mut Ui) {
        move |ui: &mut Ui| with_sidebar(ui, super::Page::Groups, |ui| g.show(ui))
    }
    vec![
        screen("groups-loading", || page(GroupsPage::new())),
        screen("groups-error", || {
            let mut g = GroupsPage::new();
            g.data =
                Some(Err("não deu para falar com o servidor: tempo esgotado (https://rdesk.exemplo.com.br)".into()));
            page(g)
        }),
        screen("groups-empty", || page(GroupsPage::sample(Vec::new(), GroupsPage::sample_people(3)))),
        screen("groups-many", || page(GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14)))),
        screen("groups-computers-search", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.machine_search = "pc".into();
            page(g)
        }),
        screen("groups-computers-none", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.selected = Some(4);
            g.machines = Some((4, Ok(Vec::new())));
            page(g)
        }),
        screen("groups-computers-error", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.machines = Some((1, Err("HTTP 404: o servidor ainda não tem esta lista (atualize o servidor)".into())));
            page(g)
        }),
        screen("groups-members", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.tab = Tab::Members;
            page(g)
        }),
        screen("groups-add-person", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(30));
            g.selected = Some(2);
            g.sys_admin = true;
            g.tab = Tab::Members;
            g.member_search = "a".into();
            page(g)
        }),
        screen("groups-member-role", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.tab = Tab::Members;
            g.role_edit = Some(RoleEdit {
                gid: 1,
                uid: 2,
                email: "maria.aparecida.de.oliveira.figueiredo@empresa-de-tecnologia.com.br".into(),
                perms: GroupPerms::COMPUTERS,
            });
            page(g)
        }),
        screen("groups-add-computer", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.machines = Some((1, Ok(Vec::new())));
            g.machine_pick = Some(MachinePick {
                gid: 1,
                machine: Some(5),
                changing: false,
                choice: ProfileChoice::new(7, Some(now() + 7 * 86_400)),
                search: String::new(),
            });
            page(g)
        }),
        screen("groups-rename", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.rename = Some("Equipe de suporte técnico do escritório central".into());
            page(g)
        }),
        screen("groups-new", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.new_group = Some("Oficina de robótica da escola".into());
            page(g)
        }),
        screen("groups-confirm-remove", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.tab = Tab::Members;
            g.confirm = Some(Confirm::RemoveMember {
                gid: 1,
                uid: 2,
                email: "maria.aparecida.de.oliveira.figueiredo@empresa-de-tecnologia.com.br".into(),
            });
            page(g)
        }),
        screen("groups-confirm-delete", || {
            let mut g = GroupsPage::sample(GroupsPage::sample_groups(), GroupsPage::sample_people(14));
            g.confirm = Some(Confirm::Delete {
                gid: 1,
                name: "Equipe de suporte técnico do escritório central de São Paulo".into(),
            });
            page(g)
        }),
    ]
}
