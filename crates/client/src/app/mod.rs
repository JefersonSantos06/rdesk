//! The desktop app: one window with its pages (Computers, This computer, Settings, and
//! Admin for system admins), a tray icon, and the built-in host. Nothing but the sign-in
//! screen is available until the user signs in to an rdesk server. Several servers may be
//! saved; the app shows one at a time and changes from the account at the bottom of the
//! sidebar. Closing the window keeps it in the tray, like AnyDesk; a second launch just
//! shows the running window.

mod access;
mod account;
mod add_computer;
mod admin;
mod agent_keys;
mod autostart;
mod computers;
#[cfg(feature = "host")]
mod extend;
#[cfg(feature = "host")]
mod extend_panel;
#[cfg(test)]
pub(crate) mod gallery;
mod groups;
#[cfg(feature = "host")]
mod host_page;
mod icon;
mod instance;
mod presence;
mod settings;
mod tray;

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use rdesk_common::t;

use crate::ui::{self, Toasts, Trailing, icons, space};

pub use autostart::{Autostart, apply as apply_autostart, current as current_autostart};

pub struct AppOpts {
    /// The rdesk binary, re-run as `rdesk connect …` for each session window.
    pub exe: PathBuf,
    /// Start hidden in the tray (autostart).
    pub minimized: bool,
    /// Replace a running instance instead of handing over to it (restart as admin).
    pub takeover: bool,
}

pub(crate) enum AppCmd {
    Show,
    Quit,
    ToggleHost,
    CopyFingerprint,
    /// The keyboard-and-mouse group: stop it if it runs, else open the Mesa page.
    Group,
    /// Show the Mesa page.
    Desk,
}

/// The pages of the window. A page asks to show another by setting its `go_to`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Page {
    Computers,
    #[cfg(feature = "host")]
    ThisComputer,
    /// The keyboard-and-mouse group ("Mesa").
    #[cfg(feature = "host")]
    Desk,
    Groups,
    Settings,
    Admin,
}

pub fn run(opts: AppOpts) -> Result<()> {
    let (tx, rx) = channel::<AppCmd>();
    let ctx_slot: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
    let guard = {
        let (tx, ctx_slot) = (tx.clone(), ctx_slot.clone());
        instance::acquire(opts.takeover, move |m| {
            let _ = tx.send(match m {
                instance::Msg::Show => AppCmd::Show,
                instance::Msg::Quit => AppCmd::Quit,
            });
            if let Some(c) = ctx_slot.get() {
                c.request_repaint();
            }
        })?
    };
    let Some(guard) = guard else {
        // Another copy is running; it has been asked to show its window.
        return Ok(());
    };

    let settings = computers::load_client_config().app;
    let hidden = opts.minimized || settings.start_minimized;
    let size = 64;
    let icon = egui::IconData { rgba: icon::rgba(size), width: size, height: size };
    let native = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("rdesk")
            .with_app_id("rdesk")
            .with_icon(Arc::new(icon))
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([900.0, 600.0])
            .with_visible(!hidden),
        ..Default::default()
    };
    let exe = opts.exe.clone();
    eframe::run_native(
        "rdesk",
        native,
        Box::new(move |cc| {
            let ctx = cc.egui_ctx.clone();
            if let Some(rs) = &cc.wgpu_render_state {
                crate::gpu::log_device_loss(&rs.device, "app");
            }
            ui::install(&ctx);
            let _ = ctx_slot.set(ctx.clone());
            let tray = match tray::Tray::create(tx.clone(), ctx.clone(), cfg!(feature = "host")) {
                Ok(t) => Some(t),
                Err(e) => {
                    tracing::warn!("no tray icon: {e:#}");
                    None
                }
            };
            if tray.is_none() && hidden {
                // Without a tray there would be no way to bring the window back.
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            }
            Ok(Box::new(App::new(exe, ctx, tray, rx, guard, hidden)))
        }),
    )
    .map_err(|e| anyhow!("app window: {e}"))
}

struct App {
    page: Page,
    account: account::Account,
    admin: admin::AdminPage,
    groups: groups::GroupsPage,
    computers: computers::Computers,
    #[cfg(feature = "host")]
    host: host_page::HostPage,
    /// A keyboard-and-mouse group here.
    #[cfg(feature = "host")]
    extend: extend::Extend,
    /// The Mesa page's arrangement, once shown (made again each time the page is opened).
    #[cfg(feature = "host")]
    desk: Option<extend_panel::Panel>,
    /// This system can capture the keyboard and mouse.
    #[cfg(feature = "host")]
    extend_capture: bool,
    settings: settings::SettingsPage,
    tray: Option<tray::Tray>,
    toasts: Toasts,
    cmds: Receiver<AppCmd>,
    quitting: bool,
    visible: bool,
    /// Used without a server (only computers on this network), until someone signs in.
    local_mode: bool,
    /// This program file and when it was written: the Windows service replaces it with a
    /// new version, and the app then starts again from it.
    exe: PathBuf,
    exe_written: Option<std::time::SystemTime>,
    exe_checked: Instant,
    _instance: instance::Guard,
}

fn written(p: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(p).and_then(|m| m.modified()).ok()
}

/// Remember the choice of using the app without a server.
fn set_local_only(on: bool) {
    let mut cfg: rdesk_common::config::ClientConfig =
        rdesk_common::config::load_toml(rdesk_common::config::CLIENT_CONFIG).unwrap_or_default();
    if cfg.app.local_only != on {
        cfg.app.local_only = on;
        let _ = rdesk_common::config::ensure_config_dir()
            .and_then(|_| rdesk_common::config::save_toml(rdesk_common::config::CLIENT_CONFIG, &cfg));
    }
}

impl App {
    fn new(
        exe: PathBuf,
        ctx: egui::Context,
        tray: Option<tray::Tray>,
        cmds: Receiver<AppCmd>,
        guard: instance::Guard,
        hidden: bool,
    ) -> Self {
        let shared = Arc::new(Mutex::new(computers::Snapshot::default()));
        let (wtx, wrx) = tokio::sync::mpsc::unbounded_channel();
        computers::spawn_worker(shared.clone(), wrx, ctx.clone());
        let account = account::Account::new(&ctx);
        let local_mode = !account.signed_in()
            && rdesk_common::config::load_toml::<rdesk_common::config::ClientConfig>(
                rdesk_common::config::CLIENT_CONFIG,
            )
            .map(|c| c.app.local_only)
            .unwrap_or(false);
        #[cfg(feature = "host")]
        let host = {
            let mut h = host_page::HostPage::new(exe.clone(), ctx.clone());
            // A registered computer has its own credential: it stays reachable with nobody signed in
            // (and one asking a server to add it keeps asking). Without a server, the host
            // serves the local network.
            if (account.signed_in() || local_mode || host_page::runs_signed_out()) && host_page::remembered_enabled() {
                h.start();
            }
            h
        };
        Self {
            page: Page::Computers,
            account,
            admin: admin::AdminPage::new(),
            groups: groups::GroupsPage::new(),
            computers: computers::Computers::new(exe.clone(), shared, wtx),
            #[cfg(feature = "host")]
            host,
            #[cfg(feature = "host")]
            extend: extend::Extend::new(ctx.clone()),
            #[cfg(feature = "host")]
            desk: None,
            #[cfg(feature = "host")]
            extend_capture: crate::extend::capture::available(),
            settings: settings::SettingsPage::new(exe.clone()),
            visible: !hidden || tray.is_none(),
            local_mode,
            exe_written: written(&exe),
            exe_checked: Instant::now(),
            exe: exe.clone(),
            tray,
            toasts: Toasts::default(),
            cmds,
            quitting: false,
            _instance: guard,
        }
    }

    /// The group mail this computer's host brought, and the group running here.
    #[cfg(feature = "host")]
    fn poll_group(&mut self, ctx: &egui::Context) {
        let mail = self.host.group_mail();
        let asked = self.extend.pending.is_some();
        let toasts = self.with_here(|extend, here| extend.poll(&mail, here)).unwrap_or_default();
        for text in toasts {
            self.toasts.push(text, false);
        }
        // Someone asks: the window shows, even from the tray.
        if !asked && self.extend.pending.is_some() && !self.visible {
            self.show_window(ctx);
        }
        self.host.set_fast_status(self.extend.running());
    }

    /// `f` with how this app sees itself, once its host runs.
    #[cfg(feature = "host")]
    fn with_here<R>(&mut self, f: impl FnOnce(&mut extend::Extend, &extend::Here) -> R) -> Option<R> {
        let me = self.host.me()?;
        let (machines, session, rt) = (self.computers.machine_list(), self.account.session().cloned(), self.host.rt());
        let here = extend::Here {
            me,
            user: session.as_ref().map(|s| s.user.id),
            session: session.as_ref(),
            machines: &machines,
            rt: &rt,
            loaded: session.is_some() && self.computers.list_loaded(),
            group_sessions: self.host.group_sessions(),
            swap_cmd_ctrl: self.settings.swap_cmd_ctrl(),
            pointer_here: self.host.group_pointer_here(),
        };
        Some(f(&mut self.extend, &here))
    }

    /// This computer's name in a group.
    #[cfg(feature = "host")]
    fn my_name(&self) -> String {
        self.host.this_machine.as_ref().map(|m| m.name.clone()).unwrap_or_else(rdesk_common::local_hostname)
    }

    /// The Mesa page's arrangement, from what was saved and this computer's screens now.
    #[cfg(feature = "host")]
    fn open_desk(&mut self) {
        let Some(me) = self.host.me() else { return };
        let s = crate::extend::capture::screens();
        let size = if s.is_empty() {
            (1920, 1080)
        } else {
            let w = s.iter().map(|r| r.x + r.w as i32).max().unwrap_or(1920) - s.iter().map(|r| r.x).min().unwrap_or(0);
            let h = s.iter().map(|r| r.y + r.h as i32).max().unwrap_or(1080) - s.iter().map(|r| r.y).min().unwrap_or(0);
            (w, h)
        };
        let missing = crate::extend::capture::ready().err().map(|e| format!("{e:#}"));
        let may_join = self.may_join(me);
        self.desk =
            Some(extend_panel::Panel::open((me, self.my_name()), size, &extend::Saved::load(), &may_join, missing));
    }

    /// The computers on now whose keyboard and mouse this account may use.
    #[cfg(feature = "host")]
    fn may_join(&self, me: [u8; 32]) -> Vec<([u8; 32], String)> {
        let list = self.computers.machine_list();
        list.iter()
            .filter(|m| m.online)
            .filter_map(|m| rdesk_common::config::parse_host_id(&m.endpoint_id).ok().map(|h| (h, m)))
            .filter(|(h, _)| *h != me && extend::dialable(&list, h).is_some())
            .map(|(h, m)| (h, m.name.clone()))
            .collect()
    }

    /// The other computers of the group running here, by name.
    #[cfg(feature = "host")]
    fn group_names(&self) -> Option<String> {
        let me = self.host.me();
        self.extend.state().map(|st| {
            st.members
                .iter()
                .filter(|(h, ..)| Some(*h) != me)
                .map(|(_, n, _)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        })
    }

    /// The Mesa page: the arrangement, and the group started, changed or stopped.
    #[cfg(feature = "host")]
    fn desk_page(&mut self, ui: &mut egui::Ui) {
        let Some(me) = self.host.me() else {
            self.desk = None;
            ui::page_title(ui, t!("Desk", "Mesa"), None);
            ui.add_space(space::M);
            ui::paragraph(
                ui,
                t!(
                    "The desk reaches your other computers through this computer's host. Turn it on in This computer.",
                    "A Mesa fala com os seus outros computadores pelo host deste computador. Ligue-o em Este computador."
                ),
            );
            ui.add_space(space::S);
            if ui::secondary(ui, t!("Go to This computer", "Ir para Este computador")).clicked() {
                self.page = Page::ThisComputer;
            }
            return;
        };
        if self.desk.is_none() {
            self.open_desk();
        }
        let may_join = self.may_join(me);
        let running = self.group_names();
        let state = self.extend.state();
        if let Some(p) = self.desk.as_mut() {
            p.follow(state.as_ref().map(|st| st.listener), extend::Saved::load);
        }
        let no_sound = state.map(|st| st.no_sound).unwrap_or_default();
        let action = self.desk.as_mut().and_then(|p| p.show(ui, running.as_deref(), &may_join, &no_sound));
        let me = (me, self.my_name());
        match action {
            Some(extend_panel::Action::Start(saved)) => {
                let saved = saved.keeping_listener();
                if let Err(e) = saved.save() {
                    self.toasts.push(format!("{e:#}"), true);
                }
                let id = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64);
                let owner = self.account.session().map(|s| s.user.id);
                let plan = saved.plan(id, owner, me, &self.computers.machine_list());
                match self.with_here(|extend, here| extend.start(plan, here)) {
                    Some(Err(e)) => self.toasts.push(format!("{e:#}"), true),
                    Some(Ok(())) => self.extend.listen(saved.listener()),
                    None => {}
                }
            }
            Some(extend_panel::Action::Listen(at)) => self.extend.listen(at),
            Some(extend_panel::Action::Replan(saved)) => {
                let saved = saved.keeping_listener();
                let _ = saved.save();
                if let Some(st) = self.extend.state() {
                    self.extend.replan(saved.plan(st.id, st.owner, me, &self.computers.machine_list()));
                }
            }
            Some(extend_panel::Action::Stop) => self.extend.stop(),
            Some(extend_panel::Action::Allow) => {
                // The system shows its own dialogs; the text stays until they are given.
                let _ = crate::extend::capture::open();
                if let Some(p) = self.desk.as_mut() {
                    p.missing = crate::extend::capture::ready().err().map(|e| format!("{e:#}"));
                }
            }
            None => {}
        }
    }

    /// Someone else's group asks for this computer, over the page.
    #[cfg(feature = "host")]
    fn group_dialogs(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.extend.pending.clone() else { return };
        let me = self.host.me().unwrap_or_default();
        let (who, names) = (pending.who.clone(), extend::others(&pending.plan, me));
        match extend_panel::invite(ctx, &who, &names) {
            Some(true) => {
                if let Some(Err(e)) = self.with_here(|extend, here| extend.accept(here)) {
                    self.toasts.push(format!("{e:#}"), true);
                }
            }
            Some(false) => self.extend.decline(),
            None => {}
        }
    }

    fn show_window(&mut self, ctx: &egui::Context) {
        self.visible = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        #[cfg(feature = "host")]
        {
            self.extend.quit();
            self.host.shutdown();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn handle(&mut self, cmd: AppCmd, ctx: &egui::Context) {
        match cmd {
            AppCmd::Show => self.show_window(ctx),
            AppCmd::Quit => self.quit(ctx),
            AppCmd::ToggleHost =>
            {
                #[cfg(feature = "host")]
                if self.account.signed_in() || self.local_mode || host_page::runs_signed_out() {
                    self.host.toggle();
                } else {
                    self.show_window(ctx);
                }
            }
            AppCmd::Group =>
            {
                #[cfg(feature = "host")]
                if self.extend.running() {
                    self.extend.stop();
                } else {
                    self.show_window(ctx);
                    self.go(Page::Desk, ctx);
                }
            }
            AppCmd::Desk => {
                self.show_window(ctx);
                #[cfg(feature = "host")]
                self.go(Page::Desk, ctx);
            }
            AppCmd::CopyFingerprint => {
                #[cfg(feature = "host")]
                if let Some(fp) = self.host.fingerprint_text() {
                    // The window may be hidden: go straight to the system clipboard.
                    let copied = {
                        let _g = rdesk_common::clipboard::in_use();
                        arboard::Clipboard::new().and_then(|mut c| c.set_text(fp))
                    };
                    match copied {
                        Ok(()) => {}
                        Err(e) => tracing::warn!("clipboard: {e}"),
                    }
                }
            }
        }
    }

    /// Messages the pages left since the last frame go to the corner.
    fn collect_toasts(&mut self) {
        let mut all = Vec::new();
        all.extend(self.computers.toast.take());
        #[cfg(feature = "host")]
        all.extend(self.host.toast.take());
        all.extend(self.settings.toast.take());
        all.extend(self.account.toast.take());
        all.extend(self.admin.toast.take());
        all.extend(self.groups.toast.take());
        all.sort_by_key(|t| t.2);
        for (text, error, _) in all {
            self.toasts.push(text, error);
        }
    }

    fn go(&mut self, page: Page, ctx: &egui::Context) {
        self.page = page;
        match page {
            Page::Settings => self.settings.refresh(),
            Page::Admin => self.admin.reload(ctx, self.account.session()),
            Page::Groups => self.groups.reload(ctx),
            #[cfg(feature = "host")]
            Page::Desk => self.open_desk(),
            _ => {}
        }
    }

    /// What the sidebar shows now.
    fn sidebar_model(&self) -> Sidebar {
        #[cfg(feature = "host")]
        let host = {
            let p = ui::palette_for(true);
            let color = if !self.host.running() {
                p.muted
            } else if self.host.in_use() {
                p.warning
            } else {
                p.success
            };
            Some((color, self.host.summary()))
        };
        #[cfg(not(feature = "host"))]
        let host = None;
        Sidebar {
            page: self.page,
            signed_in: self.account.signed_in(),
            admin: self.account.is_admin(),
            pending: self.computers.pending_requests(),
            host,
            account: self.account.session().map(|s| (s.user.email.clone(), s.server_name.clone())),
            saved: self.account.saved().iter().map(|s| (s.clone(), self.account.is_active(s))).collect(),
            #[cfg(test)]
            open_menu: false,
            sessions: self.computers.open_sessions(),
            #[cfg(feature = "host")]
            desk: self.extend_capture.then(|| self.extend.running()),
            #[cfg(not(feature = "host"))]
            desk: None,
        }
    }

    /// What the sidebar asked for.
    fn nav(&mut self, n: Nav, ctx: &egui::Context) {
        match n {
            Nav::Go(page) => self.go(page, ctx),
            Nav::Switch(key) => {
                // Out of the local-network mode: an account whose sign-in ended asks for it.
                if self.local_mode {
                    self.local_mode = false;
                    set_local_only(false);
                }
                self.account.switch_to(ctx, &key);
            }
            Nav::AddServer => self.account.start_adding(),
        }
    }
}

/// What the sidebar asks for.
pub(super) enum Nav {
    Go(Page),
    /// Use this saved account ([`rdesk_common::account::Session::key`]).
    Switch(String),
    /// Sign in to one more server.
    AddServer,
}

/// The sidebar's contents (kept apart from the pages so it can be drawn on its own).
pub(super) struct Sidebar {
    pub page: Page,
    pub signed_in: bool,
    pub admin: bool,
    /// Computers waiting for this user's approval.
    pub pending: usize,
    /// The host's dot color and summary ("on", "in use by ana"…).
    #[cfg_attr(not(feature = "host"), allow(dead_code))]
    pub host: Option<(egui::Color32, String)>,
    /// Signed in as (e-mail, server name).
    pub account: Option<(String, String)>,
    /// Every saved account, and whether it is the one in use.
    pub saved: Vec<(rdesk_common::account::Session, bool)>,
    /// The gallery: draw the server menu open.
    #[cfg(test)]
    pub open_menu: bool,
    /// Session windows open from this app.
    pub sessions: usize,
    /// The Mesa page is offered (this system can share its keyboard and mouse), and whether
    /// its group runs now.
    #[cfg_attr(not(feature = "host"), allow(dead_code))]
    pub desk: Option<bool>,
}

/// The sidebar; returns what was clicked.
pub(super) fn sidebar(ui: &mut egui::Ui, m: &Sidebar) -> Option<Nav> {
    let p = ui::pal(ui);
    let mut go = None;
    let mut nav = None;
    ui.add_space(space::S);
    ui.horizontal(|ui| {
        ui.add_space(space::S);
        ui.label(egui::RichText::new("rdesk").size(22.0).strong());
    });
    ui.add_space(space::M);
    let mut item = |ui: &mut egui::Ui, page: Page, icon: &str, label: &str, trailing: Trailing| {
        if ui::nav_item(ui, icon, label, m.page == page, trailing).clicked() {
            go = Some(page);
        }
    };
    item(ui, Page::Computers, icons::DESKTOP, t!("Computers", "Computadores"), Trailing::Count(m.pending));
    #[cfg(feature = "host")]
    {
        let (dot, _) = m.host.clone().unwrap_or((p.muted, String::new()));
        item(ui, Page::ThisComputer, icons::HOUSE, t!("This computer", "Este computador"), Trailing::Dot(dot));
        if let Some(on) = m.desk {
            let trailing = if on { Trailing::Dot(p.success) } else { Trailing::None };
            item(ui, Page::Desk, icons::KEYBOARD, t!("Desk", "Mesa"), trailing);
        }
    }
    if m.signed_in {
        item(ui, Page::Groups, icons::USERS_THREE, t!("Groups", "Grupos"), Trailing::None);
    }
    if m.admin {
        item(ui, Page::Admin, icons::SHIELD_CHECK, "Admin", Trailing::None);
    }

    // The bottom: settings, then who is signed in.
    ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
        ui.add_space(space::S);
        let account = egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui::row(
                ui,
                |ui| match &m.account {
                    Some((email, server)) => {
                        ui::avatar(ui, email, 28.0);
                        ui.vertical(|ui| {
                            ui.add(egui::Label::new(server.as_str()).truncate().selectable(false));
                            ui.add(
                                egui::Label::new(ui::muted(email.as_str()).size(ui::size::SMALL))
                                    .truncate()
                                    .selectable(false),
                            );
                        });
                    }
                    None => {
                        ui.label(egui::RichText::new(icons::WIFI_SLASH).size(ui::size::ICON).color(p.muted));
                        ui.add(
                            egui::Label::new(ui::muted(t!("Without a server", "Sem servidor")).size(ui::size::SMALL))
                                .truncate()
                                .selectable(false),
                        );
                    }
                },
                |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(icons::CARET_UP).color(p.muted)).selectable(false));
                },
            );
        });
        let resp = account
            .response
            .interact(egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(t!("Change server", "Trocar servidor"));
        #[cfg(test)]
        if m.open_menu {
            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&resp));
        }
        egui::Popup::menu(&resp).align(egui::RectAlign::TOP_START).width(resp.rect.width().max(240.0)).show(|ui| {
            if !m.saved.is_empty() {
                ui.label(ui::muted(t!("Servers", "Servidores")).size(ui::size::SMALL));
                for (s, active) in &m.saved {
                    let state = if s.expired() {
                        rdesk_common::tf!("{} · sign in again", "{} · entre de novo", s.user.email)
                    } else {
                        s.user.email.clone()
                    };
                    let mut text = egui::text::LayoutJob::default();
                    let body = egui::FontId::proportional(ui::size::BODY);
                    let small = egui::FontId::proportional(ui::size::SMALL);
                    text.append(
                        &s.server_name,
                        0.0,
                        egui::TextFormat { font_id: body, color: p.text, ..Default::default() },
                    );
                    text.append(
                        &format!("\n{state}"),
                        0.0,
                        egui::TextFormat { font_id: small, color: p.muted, ..Default::default() },
                    );
                    if ui.add(egui::Button::selectable(*active, text).min_size(egui::Vec2::new(0.0, 40.0))).clicked()
                        && !active
                    {
                        nav = Some(Nav::Switch(s.key()));
                    }
                }
                ui.separator();
            }
            if account::menu_item(ui, icons::PLUS, t!("Add a server", "Adicionar servidor")).clicked() {
                nav = Some(Nav::AddServer);
            }
            if account::menu_item(ui, icons::GEAR_SIX, t!("Manage accounts", "Gerenciar contas")).clicked() {
                go = Some(Page::Settings);
            }
        });
        ui.separator();
        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
            // Top-down again, at the end of the bottom-up space.
            let h = 36.0 * if m.sessions > 0 { 2.0 } else { 1.0 } + space::S;
            ui.add_space((ui.available_height() - h).max(0.0));
            if m.sessions > 0 {
                let text = rdesk_common::tf!("{} open session(s)", "{} sessão(ões) aberta(s)", m.sessions);
                ui.horizontal(|ui| {
                    ui.add_space(space::S);
                    ui.label(egui::RichText::new(icons::MONITOR).color(p.accent));
                    ui.add(egui::Label::new(ui::muted(text).size(ui::size::SMALL)).truncate());
                });
            }
            if ui::nav_item(
                ui,
                icons::GEAR_SIX,
                t!("Settings", "Configurações"),
                m.page == Page::Settings,
                Trailing::None,
            )
            .clicked()
            {
                go = Some(Page::Settings);
            }
        });
    });
    nav.or(go.map(Nav::Go))
}

/// The sidebar's width: room for the longest Portuguese label plus a count.
pub(super) const SIDEBAR_WIDTH: f32 = 220.0;

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(cmd) = self.cmds.try_recv() {
            self.handle(cmd, ctx);
        }
        self.account.tick();
        self.computers.tick();
        if std::mem::take(&mut self.computers.quit_requested) {
            self.quit(ctx);
        }
        self.settings.tick();
        self.admin.tick(ctx, self.account.session());
        self.groups.tick(ctx);
        // A group's computer opens like one of the Computers page (its windows, its account).
        if let Some((m, terminal)) = self.groups.open.take() {
            self.computers.open_from_elsewhere(&m, terminal);
        }
        if std::mem::take(&mut self.account.changed) {
            // A different account (or none): its list, nothing of the previous one's.
            self.computers.reset();
            self.groups = groups::GroupsPage::new();
            self.admin = admin::AdminPage::new();
            if self.page == Page::Groups {
                self.groups.reload(ctx);
            }
            if self.page == Page::Admin {
                self.admin.reload(ctx, self.account.session());
            }
            // Signing in ends the local-network-only mode (signing out shows the sign-in page).
            if self.account.signed_in() && self.local_mode {
                self.local_mode = false;
                set_local_only(false);
            }
            if !self.account.signed_in() && self.page == Page::Groups {
                self.page = Page::Computers;
            }
            if !self.account.is_admin() && self.page == Page::Admin {
                self.page = Page::Computers;
            }
            // An unregistered host depends on someone being signed in; a registered one does not.
            #[cfg(feature = "host")]
            {
                if self.account.signed_in() || self.local_mode {
                    if host_page::remembered_enabled() && !self.host.running() {
                        self.host.start();
                    }
                } else if !host_page::runs_signed_out() {
                    self.host.suspend();
                }
            }
        }
        #[cfg(feature = "host")]
        {
            self.host.tick();
            if self.host.quit_requested {
                self.host.quit_requested = false;
                self.quit(ctx);
            }
            // This computer, as both pages see it.
            self.computers.this_host = self.host.this_id();
            self.computers.this_registered = self.host.registration_text();
            self.host.this_machine = self.computers.this_machine();
            self.poll_group(ctx);
            if std::mem::take(&mut self.computers.register_here) {
                self.host.ask_register();
            }
            if std::mem::take(&mut self.computers.unregister_here) {
                self.host.ask_unregister(ctx);
            }
            if let Some(m) = self.host.manage_access.take() {
                self.computers.manage_access_of(ctx, m);
                self.page = Page::Computers;
            }
            let (summary, on) = (self.host.summary(), self.host.running());
            let extend = match self.group_names() {
                Some(names) => tray::Extend::On(names),
                None if self.extend_capture && on => tray::Extend::Off,
                None => tray::Extend::Unavailable,
            };
            if let Some(t) = &mut self.tray {
                t.update(&summary, on, extend);
            }
        }

        // Updated underneath (the service installed a new version): start again from it, once no
        // session window of this copy is open.
        if self.exe_checked.elapsed() >= Duration::from_secs(60) {
            self.exe_checked = Instant::now();
            let now = written(&self.exe);
            if now.is_some() && now != self.exe_written && self.computers.open_sessions() == 0 {
                // No console window for it: this one has none to share.
                let mut cmd = rdesk_common::std_command(&self.exe);
                cmd.args(["ui", "--takeover"]);
                if !self.visible {
                    cmd.arg("--minimized");
                }
                match cmd.spawn() {
                    Ok(_) => {
                        tracing::info!("this program was updated: starting the new version");
                        self.quit(ctx);
                    }
                    Err(e) => {
                        tracing::warn!("starting the updated program: {e}");
                        self.exe_written = now;
                    }
                }
            }
        }

        // The close button hides to the tray (unless quitting or there is no tray).
        if ctx.input(|i| i.viewport().close_requested())
            && !self.quitting
            && self.tray.is_some()
            && self.settings.app_settings().close_to_tray
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.visible = false;
        }
        // Keep polling sessions/jobs even while hidden.
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.collect_toasts();
        let page_frame = |p: &ui::Palette| {
            egui::Frame::new().fill(p.bg).inner_margin(egui::Margin::symmetric(space::XL as i8, space::L as i8 + 4))
        };
        let p = ui::pal(ui);
        if (!self.account.signed_in() && !self.local_mode) || self.account.adding {
            #[cfg(feature = "host")]
            let host = &mut self.host;
            let mut go_local = false;
            egui::CentralPanel::default().frame(page_frame(&p)).show(ui, |ui| {
                go_local = self.account.login_screen(ui, |_ui, _server| {
                    #[cfg(feature = "host")]
                    host.join_section(_ui, _server);
                });
            });
            if go_local {
                self.local_mode = true;
                set_local_only(true);
                self.page = Page::Computers;
                #[cfg(feature = "host")]
                if host_page::remembered_enabled() && !self.host.running() {
                    self.host.start();
                }
            }
            self.toasts.show(&ctx);
            return;
        }
        let model = self.sidebar_model();
        let clicked = egui::Panel::left("nav")
            .exact_size(SIDEBAR_WIDTH)
            .resizable(false)
            .frame(egui::Frame::new().fill(p.bg_alt).inner_margin(egui::Margin::same(space::S as i8)))
            .show(ui, |ui| sidebar(ui, &model))
            .inner;
        if let Some(n) = clicked {
            self.nav(n, &ctx);
        }
        let mut sign_in = false;
        egui::CentralPanel::default().frame(page_frame(&p)).show(ui, |ui| match self.page {
            Page::Computers => self.computers.show(ui, self.account.signed_in()),
            #[cfg(feature = "host")]
            Page::ThisComputer => self.host.show(ui),
            #[cfg(feature = "host")]
            Page::Desk => self.desk_page(ui),
            Page::Settings => sign_in = self.settings.show(ui, &mut self.account, self.local_mode),
            Page::Admin => self.admin.show(ui, self.account.session()),
            Page::Groups => self.groups.show(ui),
        });
        if sign_in {
            // Leave the local-network mode: the sign-in screen shows.
            self.local_mode = false;
            set_local_only(false);
        }
        // A page asked for another one.
        let wanted = self.computers.go_to.take();
        #[cfg(feature = "host")]
        let wanted = wanted.or(self.host.go_to.take());
        if let Some(page) = wanted {
            self.go(page, &ctx);
        }
        #[cfg(feature = "host")]
        self.group_dialogs(&ctx);
        self.toasts.show(&ctx);
    }

    fn on_exit(&mut self) {
        #[cfg(feature = "host")]
        {
            self.extend.quit();
            self.host.shutdown();
        }
    }
}
