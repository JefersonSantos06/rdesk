//! The keyboard-and-mouse window: a session with no picture, to drive a computer whose screen
//! is right there (a Mac on the desk, from the PC next to it), like a KVM switch. The host
//! captures nothing; a click on the window hands this keyboard and mouse to it, and
//! Ctrl+Alt+Esc takes them back.
//!
//! While it has them the pointer is hidden and held in the window, and its movement goes as
//! offsets ([`InputEvent::MouseMoveBy`]), as far as this computer's own pointer would have
//! moved; keys go as physical keys, like in the session window. On Windows the keys the system
//! keeps for itself (the Windows key, Alt+Tab) go too, through a keyboard hook.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use egui::{Margin, RichText, ViewportId};
use egui_wgpu::winit::Painter;
use egui_winit::winit;
use rdesk_common::{t, tf};
use rdesk_proto::{Access, ExtClient, Feature, HostInfo, InputEvent, Key, MouseButton, Perm, Perms};
use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{DeviceEvent, DeviceId, ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{CursorGrabMode, Window, WindowId};

use crate::conn::{self, Cmd, ConnectOpts, Handle, PasswordAnswer, PasswordReply, Status, UiEvent};
use crate::keys;
use crate::ui::{self, Tone, icons, size, space};

pub struct InputOnlyOpts {
    pub connect: ConnectOpts,
    pub swap_cmd_ctrl: bool,
    /// Started by the app: a line on standard input brings the window forward.
    pub control_stdin: bool,
    /// The account the computer was opened with ("server · e-mail"), in the title.
    pub account: Option<String>,
}

/// How often the lock keys here are looked at while the keyboard is given (a Mac's Caps Lock
/// never reaches the window as a key).
#[cfg(target_os = "macos")]
const LOCKS_EVERY: Duration = Duration::from_millis(150);

/// What the event loop is woken with.
#[derive(Debug)]
enum Ev {
    Ui(UiEvent),
    /// A key from the keyboard hook (Windows, while the keyboard is given).
    #[cfg_attr(not(windows), allow(dead_code))]
    Key {
        code: KeyCode,
        down: bool,
    },
}

/// The session for a connection that only takes the keyboard and mouse: no picture, no sound.
pub fn connect_opts(mut opts: ConnectOpts) -> ConnectOpts {
    opts.video = false;
    opts.audio = None;
    opts.extensions.audio = false;
    opts.extensions.auto_quality = false;
    opts.extensions.cursor = false;
    opts.extensions.cursor_shape = false;
    opts.extensions.max_size = None;
    opts
}

pub fn run(opts: InputOnlyOpts) -> Result<()> {
    let event_loop = EventLoop::<Ev>::with_user_event().build()?;
    if opts.control_stdin {
        let proxy = event_loop.create_proxy();
        std::thread::Builder::new().name("rdesk-control".into()).spawn(move || {
            use std::io::BufRead as _;
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if let Some(r) = conn::Raise::parse(&line) {
                    let _ = proxy.send_event(Ev::Ui(UiEvent::Raise(r)));
                }
            }
        })?;
    }
    let name = opts.connect.name.clone();
    let proxy = event_loop.create_proxy();
    let handle = conn::spawn(connect_opts(opts.connect), move |ev| {
        let _ = proxy.send_event(Ev::Ui(ev));
    });
    let mut app = App::new(handle, name, opts.swap_cmd_ctrl, event_loop.create_proxy());
    app.account = opts.account;
    event_loop.run_app(&mut app)?;
    let _ = app.handle.cmd.send(Cmd::Quit);
    Ok(())
}

struct Gfx {
    window: Arc<Window>,
    state: egui_winit::State,
    painter: Painter,
}

struct PasswordPrompt {
    host: String,
    error: Option<String>,
    can_remember: bool,
    reply: PasswordReply,
    text: zeroize::Zeroizing<String>,
    remember: bool,
    focused: bool,
}

/// How the pointer is held while the mouse is given.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Grab {
    Off,
    /// Held in place by the system: movement comes as raw offsets (macOS, Wayland).
    Locked,
    /// Kept in the window and put back in its middle: movement is how far it went, as this
    /// computer's own pointer moves (Windows, X11). `last` is where it was.
    Recenter {
        last: PhysicalPosition<f64>,
    },
}

/// Pointer movement waiting to go: whole pixels go, the rest waits for more.
#[derive(Debug, Default)]
pub struct Motion {
    x: f64,
    y: f64,
}

impl Motion {
    pub fn add(&mut self, dx: f64, dy: f64) {
        if dx.is_finite() && dy.is_finite() {
            self.x += dx;
            self.y += dy;
        }
    }

    /// The whole pixels so far, in pieces that fit the event (none when it has not moved a
    /// whole pixel yet).
    pub fn take(&mut self) -> Vec<(i16, i16)> {
        let (mut x, mut y) = (self.x.trunc(), self.y.trunc());
        self.x -= x;
        self.y -= y;
        let mut out = Vec::new();
        while x != 0.0 || y != 0.0 {
            let step = |v: f64| v.clamp(i16::MIN as f64, i16::MAX as f64);
            let (sx, sy) = (step(x), step(y));
            out.push((sx as i16, sy as i16));
            x -= sx;
            y -= sy;
        }
        out
    }

    pub fn clear(&mut self) {
        *self = Motion::default();
    }
}

/// The keys that take the keyboard and mouse back: Ctrl+Alt+Esc (Ctrl+Option+Esc on a Mac),
/// as pressed here (`held`: the keys down here before this one).
pub fn is_release(held: &BTreeSet<Key>, key: Key) -> bool {
    let any = |a, b| held.contains(&a) || held.contains(&b);
    key == Key::Escape && any(Key::ControlLeft, Key::ControlRight) && any(Key::AltLeft, Key::AltRight)
}

/// Why the keyboard and mouse cannot be given to this computer, if they cannot.
pub fn refusal(host: &str, access: Access, perms: Option<Perms>, features: Option<&[Feature]>) -> Option<String> {
    let input = perms.map_or(access.input, |p| p.has(Perm::Input));
    if !input {
        return Some(tf!(
            "Your access to {host} does not include the keyboard and mouse.",
            "Seu acesso a {host} não inclui o teclado e o mouse."
        ));
    }
    match features {
        Some(f) if !f.contains(&Feature::RelativeMouse) => Some(tf!(
            "The rdesk on {host} is too old for keyboard and mouse only: update it there.",
            "O rdesk em {host} é antigo demais para só teclado e mouse: atualize-o lá."
        )),
        _ => None,
    }
}

/// The keys that take the keyboard and mouse back, as this keyboard calls them.
fn release_keys() -> &'static str {
    if cfg!(target_os = "macos") { "Ctrl+Option+Esc" } else { "Ctrl+Alt+Esc" }
}

struct App {
    handle: Handle,
    #[cfg_attr(not(windows), allow(dead_code))]
    proxy: EventLoopProxy<Ev>,
    name: String,
    account: Option<String>,
    egui: egui::Context,
    gfx: Option<Gfx>,
    status: Status,
    password: Option<PasswordPrompt>,
    fatal: Option<String>,
    host: Option<HostInfo>,
    access: Access,
    perms: Option<Perms>,
    /// What the host's extensions offer (`None`: not known yet).
    features: Option<Vec<Feature>>,
    connected: bool,
    grab: Grab,
    /// Give the keyboard and mouse once this frame is drawn (the button was clicked).
    want_grab: bool,
    motion: Motion,
    /// Keys down here (before swapping Cmd and Ctrl), and mouse buttons sent down.
    held: BTreeSet<Key>,
    buttons: Vec<MouseButton>,
    swap_cmd_ctrl: bool,
    #[cfg(windows)]
    hook: Option<hook::Hook>,
    #[cfg(target_os = "macos")]
    locks_here: Option<keys::Locks>,
    #[cfg(target_os = "macos")]
    locks_checked: Instant,
    toasts: ui::Toasts,
    next_repaint: Option<Instant>,
}

impl App {
    fn new(handle: Handle, name: String, swap_cmd_ctrl: bool, proxy: EventLoopProxy<Ev>) -> Self {
        let egui = egui::Context::default();
        ui::install(&egui);
        Self {
            handle,
            proxy,
            name,
            account: None,
            egui,
            gfx: None,
            status: Status::Connecting,
            password: None,
            fatal: None,
            host: None,
            access: Access::FULL,
            perms: None,
            features: None,
            connected: false,
            grab: Grab::Off,
            want_grab: false,
            motion: Motion::default(),
            held: BTreeSet::new(),
            buttons: Vec::new(),
            swap_cmd_ctrl,
            #[cfg(windows)]
            hook: None,
            #[cfg(target_os = "macos")]
            locks_here: None,
            #[cfg(target_os = "macos")]
            locks_checked: Instant::now(),
            toasts: ui::Toasts::default(),
            next_repaint: None,
        }
    }

    fn send(&self, c: Cmd) {
        let _ = self.handle.cmd.send(c);
    }

    fn input(&self, ev: InputEvent) {
        if self.connected {
            self.send(Cmd::Input(ev));
        }
    }

    fn host_name(&self) -> String {
        self.host.as_ref().map(|h| h.hostname.clone()).unwrap_or_else(|| self.name.clone())
    }

    fn refusal(&self) -> Option<String> {
        refusal(&self.host_name(), self.access, self.perms, self.features.as_deref())
    }

    /// Connected, and the host takes moves by an offset.
    fn ready(&self) -> bool {
        self.connected && self.features.is_some() && self.refusal().is_none()
    }

    fn request_redraw(&self) {
        if let Some(g) = &self.gfx {
            g.window.request_redraw();
        }
    }

    fn update_title(&self) {
        if let Some(g) = &self.gfx {
            let host = self.host_name();
            let what = t!("keyboard and mouse", "teclado e mouse");
            match &self.account {
                Some(a) => g.window.set_title(&format!("rdesk — {host} ({a}) — {what} — {}", self.status)),
                None => g.window.set_title(&format!("rdesk — {host} — {what} — {}", self.status)),
            }
        }
    }

    // ---- giving and taking back the keyboard and mouse ----------------------------------

    fn start_grab(&mut self) {
        if self.grab != Grab::Off || !self.ready() {
            return;
        }
        let Some(g) = &self.gfx else { return };
        let window = g.window.clone();
        window.focus_window();
        // A Mac holds the pointer in place and reports its movement; elsewhere it is kept in
        // the window and put back in the middle, which also follows this computer's pointer
        // speed. Either way it is hidden.
        let center = middle(window.inner_size());
        let recenter = !cfg!(target_os = "macos")
            && window.set_cursor_grab(CursorGrabMode::Confined).is_ok()
            && window.set_cursor_position(center).is_ok();
        self.grab = if recenter {
            Grab::Recenter { last: center }
        } else if window.set_cursor_grab(CursorGrabMode::Locked).is_ok()
            || window.set_cursor_grab(CursorGrabMode::Confined).is_ok()
        {
            Grab::Locked
        } else {
            self.toasts.push(
                t!(
                    "This computer would not hold the mouse in the window.",
                    "Este computador não deixou prender o mouse na janela."
                ),
                true,
            );
            return;
        };
        window.set_cursor_visible(false);
        self.motion.clear();
        self.held.clear();
        self.buttons.clear();
        self.input(InputEvent::ReleaseAll);
        #[cfg(windows)]
        {
            self.hook = hook::Hook::install(self.proxy.clone());
        }
        // Caps Lock and Num Lock over there as they are here.
        if self.features.as_ref().is_some_and(|f| f.contains(&Feature::LockKeys))
            && let Some(l) = keys::locks()
        {
            self.send(Cmd::Ext(ExtClient::Locks { caps: l.caps, num: l.num }));
        }
        #[cfg(target_os = "macos")]
        {
            self.locks_here = keys::locks();
            self.locks_checked = Instant::now();
        }
        self.request_redraw();
    }

    /// Take the keyboard and mouse back: nothing stays held over there.
    fn release(&mut self) {
        if self.grab == Grab::Off {
            return;
        }
        self.grab = Grab::Off;
        #[cfg(windows)]
        {
            self.hook = None;
        }
        self.flush_motion();
        self.input(InputEvent::ReleaseAll);
        self.held.clear();
        self.buttons.clear();
        self.motion.clear();
        if let Some(g) = &self.gfx {
            let _ = g.window.set_cursor_grab(CursorGrabMode::None);
            g.window.set_cursor_visible(true);
        }
        self.request_redraw();
    }

    fn flush_motion(&mut self) {
        for (dx, dy) in self.motion.take() {
            self.input(InputEvent::MouseMoveBy { dx, dy });
        }
    }

    fn key(&mut self, code: KeyCode, down: bool) {
        let Some(key) = keys::map(code) else { return };
        if down && is_release(&self.held, key) {
            self.release();
            return;
        }
        if down {
            self.held.insert(key);
        } else {
            self.held.remove(&key);
        }
        let key = if self.swap_cmd_ctrl { keys::swap_cmd_ctrl(key) } else { key };
        self.input(InputEvent::Key { key, down });
    }

    /// A Mac's Caps Lock changed: the host's follows.
    #[cfg(target_os = "macos")]
    fn watch_locks(&mut self) {
        self.locks_checked = Instant::now();
        let Some(now) = keys::locks() else { return };
        let before = self.locks_here.replace(now);
        if before.is_none_or(|b| b == now) {
            return;
        }
        if self.features.as_ref().is_some_and(|f| f.contains(&Feature::LockKeys)) {
            self.send(Cmd::Ext(ExtClient::Locks { caps: now.caps, num: now.num }));
        } else if before.is_some_and(|b| b.caps != now.caps) {
            self.input(InputEvent::Key { key: Key::CapsLock, down: true });
            self.input(InputEvent::Key { key: Key::CapsLock, down: false });
        }
    }

    fn ctrl_alt_del(&self) {
        let keys = [Key::ControlLeft, Key::AltLeft, Key::Delete];
        for k in keys {
            self.input(InputEvent::Key { key: k, down: true });
        }
        for k in keys.iter().rev() {
            self.input(InputEvent::Key { key: *k, down: false });
        }
    }

    // ---- drawing ------------------------------------------------------------------------

    fn redraw(&mut self) {
        let Some(mut gfx) = self.gfx.take() else { return };
        let raw = gfx.state.take_egui_input(&gfx.window);
        let ctx = self.egui.clone();
        let mut out = ctx.run_ui(raw, |ui| self.ui(ui));
        gfx.state.handle_platform_output(&gfx.window, out.platform_output);
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        gfx.painter.paint_and_update_textures(
            ViewportId::ROOT,
            out.pixels_per_point,
            [0.05, 0.05, 0.05, 1.0],
            &prims,
            &mut out.textures_delta,
            Vec::new(),
            &gfx.window,
        );
        let delay = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(Duration::MAX);
        self.next_repaint = if delay.is_zero() {
            gfx.window.request_redraw();
            None
        } else if delay < Duration::from_secs(3600) {
            Some(Instant::now() + delay)
        } else {
            None
        };
        self.gfx = Some(gfx);
        if std::mem::take(&mut self.want_grab) {
            self.start_grab();
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let p = ui::pal(ui);
        let host = self.host_name();
        let grabbed = self.grab != Grab::Off;
        let fill = if grabbed { ui::tint(p.accent, if p.dark { 40 } else { 26 }) } else { p.bg };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(fill).inner_margin(Margin::same(space::L as i8)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(icons::KEYBOARD).font(ui::icon_font(size::TITLE)));
                    ui.label(RichText::new(&host).size(size::TITLE).strong());
                });
                ui::caption(ui, &self.status.to_string());
                ui.add_space(space::M);
                if let Some(msg) = self.fatal.clone() {
                    if ui::banner(ui, Tone::Danger, &msg, Some(t!("Try again", "Tentar de novo"))) {
                        self.send(Cmd::Reconnect);
                    }
                    ui.add_space(space::M);
                } else if let Some(why) = self.connected.then(|| self.refusal()).flatten() {
                    ui::banner(ui, Tone::Warning, &why, None);
                    ui.add_space(space::M);
                }
                if grabbed {
                    ui::paragraph(
                        ui,
                        &tf!(
                            "This keyboard and mouse are driving {host}.",
                            "Este teclado e este mouse estão controlando {host}."
                        ),
                    );
                    ui.add_space(space::S);
                    ui.label(
                        RichText::new(tf!(
                            "Press {} to get them back",
                            "Aperte {} para tê-los de volta",
                            release_keys()
                        ))
                        .size(size::SECTION)
                        .strong()
                        .color(p.accent),
                    );
                } else {
                    ui::paragraph(
                        ui,
                        &tf!(
                            "No picture: for a computer whose screen you can see. Click below and this keyboard \
                             and mouse drive {host}, until you press {}.",
                            "Sem imagem: para um computador cuja tela você está vendo. Clique abaixo e este \
                             teclado e este mouse controlam {host}, até você apertar {}.",
                            release_keys()
                        ),
                    );
                    ui.add_space(space::M);
                    let label = tf!("Use them on {host}", "Usar em {host}");
                    let r = ui.add_enabled_ui(self.ready(), |ui| ui::primary(ui, ui::with_icon(icons::MOUSE, &label)));
                    if r.inner.clicked() {
                        self.want_grab = true;
                    }
                    ui.add_space(space::M);
                    ui.horizontal_wrapped(|ui| {
                        let r = ui.add_enabled_ui(self.ready(), |ui| ui::secondary(ui, "Ctrl+Alt+Del"));
                        if r.inner.clicked() {
                            self.ctrl_alt_del();
                        }
                        if ui::secondary(ui, ui::with_icon(icons::SIGN_OUT, t!("Disconnect", "Desconectar"))).clicked()
                        {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                            self.send(Cmd::Quit);
                        }
                    });
                    if cfg!(target_os = "macos") {
                        ui.add_space(space::S);
                        ui::caption(
                            ui,
                            t!(
                                "Cmd+Tab and other shortcuts of this Mac stay here.",
                                "Cmd+Tab e outros atalhos deste Mac ficam aqui."
                            ),
                        );
                    }
                }
            });
        self.password_dialog(&ctx);
        self.toasts.show(&ctx);
    }

    fn password_dialog(&mut self, ctx: &egui::Context) {
        let Some(p) = &mut self.password else { return };
        let mut answer: Option<Option<PasswordAnswer>> = None;
        let title = tf!("Password for {}", "Senha de {}", p.host);
        let body = |ui: &mut egui::Ui| {
            if let Some(e) = &p.error {
                ui::banner(ui, Tone::Danger, e, None);
                ui.add_space(space::XS);
            }
            let resp = ui.add(
                egui::TextEdit::singleline(&mut *p.text)
                    .password(true)
                    .desired_width(f32::INFINITY)
                    .margin(Margin::symmetric(8, 7))
                    .hint_text(t!("Password", "Senha")),
            );
            if !p.focused {
                resp.request_focus();
                p.focused = true;
            }
            if p.can_remember {
                ui.checkbox(&mut p.remember, tf!("Remember in {}", "Guardar em {}", crate::secrets::store_name()));
            }
            resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))
        };
        let footer =
            |ui: &mut egui::Ui| ui::dialog_buttons(ui, t!("Log in", "Entrar"), false, &[t!("Cancel", "Cancelar")]);
        let d = ui::dialog_with_footer(ctx, "input-only-password", &title, 420.0, body, footer);
        match d.inner {
            (true, _) | (_, Some(ui::DialogButton::Primary)) if !p.text.is_empty() => {
                answer = Some(Some(PasswordAnswer {
                    password: zeroize::Zeroizing::new(std::mem::take(&mut *p.text)),
                    remember: p.remember,
                }));
            }
            (_, Some(ui::DialogButton::Other(_))) => answer = Some(None),
            _ if d.closed => answer = Some(None),
            _ => {}
        }
        if let Some(a) = answer {
            p.reply.send(a);
            self.password = None;
        }
    }

    fn ui_event(&mut self, el: &ActiveEventLoop, event: UiEvent) {
        match event {
            UiEvent::Status(s) => {
                self.status = s;
                self.update_title();
            }
            UiEvent::Connected(h) => {
                self.connected = true;
                self.fatal = None;
                self.host = Some(h);
                self.update_title();
            }
            UiEvent::Access(a) => {
                self.access = a;
                self.perms = None;
            }
            UiEvent::Perms(p) => self.perms = Some(p),
            UiEvent::Extensions(f) => {
                self.features = Some(f);
                if self.refusal().is_some() {
                    self.release();
                }
            }
            UiEvent::Reconnecting { .. } => {
                // Nothing typed meanwhile is replayed once it is back.
                self.connected = false;
                self.features = None;
                self.release();
            }
            UiEvent::Fatal(msg) => {
                self.connected = false;
                self.status = Status::Disconnected;
                self.fatal = Some(msg);
                self.release();
                self.update_title();
            }
            UiEvent::Notice(text) => {
                tracing::warn!("host: {text}");
                self.toasts.push_tone(text, Tone::Warning);
            }
            UiEvent::PasswordNeeded { host, error, can_remember, reply } => {
                self.release();
                if let Some(old) = self.password.take() {
                    old.reply.send(None);
                }
                self.password = Some(PasswordPrompt {
                    host,
                    error,
                    can_remember,
                    reply,
                    text: zeroize::Zeroizing::new(String::new()),
                    remember: false,
                    focused: false,
                });
                if let Some(g) = &self.gfx {
                    g.window.focus_window();
                }
            }
            UiEvent::Raise(_) => {
                if let Some(g) = &self.gfx {
                    g.window.set_visible(true);
                    g.window.set_minimized(false);
                    g.window.focus_window();
                }
            }
            UiEvent::Quit => {
                el.exit();
                return;
            }
            _ => return,
        }
        self.request_redraw();
    }
}

impl App {
    fn pass_to_egui(&mut self, event: &WindowEvent) {
        if let Some(g) = self.gfx.as_mut() {
            let resp = g.state.on_window_event(&g.window, event);
            if resp.repaint {
                g.window.request_redraw();
            }
        }
    }
}

fn middle(size: PhysicalSize<u32>) -> PhysicalPosition<f64> {
    PhysicalPosition::new(f64::from(size.width) / 2.0, f64::from(size.height) / 2.0)
}

fn remote_button(b: winit::event::MouseButton) -> Option<MouseButton> {
    use winit::event::MouseButton as W;
    Some(match b {
        W::Left => MouseButton::Left,
        W::Right => MouseButton::Right,
        W::Middle => MouseButton::Middle,
        W::Back => MouseButton::Back,
        W::Forward => MouseButton::Forward,
        W::Other(_) => return None,
    })
}

impl ApplicationHandler<Ev> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title(format!("rdesk — {} — {}", self.name, t!("keyboard and mouse", "teclado e mouse")))
            .with_inner_size(winit::dpi::LogicalSize::new(560.0, 340.0))
            .with_min_inner_size(winit::dpi::LogicalSize::new(420.0, 280.0));
        let window = Arc::new(el.create_window(attrs).expect("create window"));
        let mut painter = pollster::block_on(Painter::new(
            self.egui.clone(),
            egui_wgpu::WgpuConfiguration::default(),
            false,
            egui_wgpu::RendererOptions::default(),
        ));
        pollster::block_on(painter.set_window(ViewportId::ROOT, Some(window.clone()))).expect("init GPU surface");
        if let Some(rs) = painter.render_state() {
            crate::gpu::log_device_loss(&rs.device, "keyboard-and-mouse");
        }
        let state = egui_winit::State::new(
            self.egui.clone(),
            ViewportId::ROOT,
            &window,
            Some(window.scale_factor() as f32),
            None,
            painter.max_texture_side(),
        );
        self.gfx = Some(Gfx { window, state, painter });
        self.request_redraw();
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match &event {
            WindowEvent::CloseRequested => {
                self.release();
                self.send(Cmd::Quit);
                el.exit();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.redraw();
                return;
            }
            WindowEvent::Resized(size) => {
                if let Some(g) = self.gfx.as_mut()
                    && let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
                {
                    g.painter.on_window_resized(ViewportId::ROOT, w, h);
                }
                if let Grab::Recenter { .. } = self.grab
                    && let Some(g) = &self.gfx
                {
                    let c = middle(*size);
                    let _ = g.window.set_cursor_position(c);
                    self.grab = Grab::Recenter { last: c };
                }
            }
            // Another window took the keyboard (Win+L, a dialog): nothing stays held.
            WindowEvent::Focused(false) => self.release(),
            _ => {}
        }
        // While they are given, the keyboard and mouse go over there, not to the window.
        if self.grab != Grab::Off {
            match event {
                WindowEvent::KeyboardInput { event: kev, is_synthetic, .. } => {
                    if is_synthetic {
                        return;
                    }
                    // The hook has the keys (and this would send them twice).
                    #[cfg(windows)]
                    if self.hook.is_some() {
                        return;
                    }
                    if let PhysicalKey::Code(code) = kev.physical_key {
                        self.key(code, kev.state == ElementState::Pressed);
                    }
                }
                WindowEvent::CursorMoved { position, .. } => {
                    if let Grab::Recenter { last } = self.grab
                        && let Some(g) = &self.gfx
                    {
                        let scale = g.window.scale_factor().max(0.1);
                        self.motion.add((position.x - last.x) / scale, (position.y - last.y) / scale);
                        let size = g.window.inner_size();
                        let center = middle(size);
                        // Back to the middle before it reaches an edge.
                        let far = (position.x - center.x).abs() > f64::from(size.width) / 4.0
                            || (position.y - center.y).abs() > f64::from(size.height) / 4.0;
                        let last = if far && g.window.set_cursor_position(center).is_ok() { center } else { position };
                        self.grab = Grab::Recenter { last };
                    }
                }
                WindowEvent::MouseInput { state, button, .. } => {
                    if let Some(b) = remote_button(button) {
                        let down = state == ElementState::Pressed;
                        self.flush_motion();
                        if down {
                            self.buttons.push(b);
                        } else if !self.buttons.contains(&b) {
                            return;
                        } else {
                            self.buttons.retain(|&x| x != b);
                        }
                        self.input(InputEvent::MouseButton { button: b, down });
                    }
                }
                WindowEvent::MouseWheel { delta, .. } => {
                    let (dx, dy) = match delta {
                        MouseScrollDelta::LineDelta(x, y) => (x, y),
                        MouseScrollDelta::PixelDelta(p) => (p.x as f32 / 40.0, p.y as f32 / 40.0),
                    };
                    self.flush_motion();
                    self.input(InputEvent::Scroll { dx, dy });
                }
                WindowEvent::CursorEntered { .. }
                | WindowEvent::CursorLeft { .. }
                | WindowEvent::ModifiersChanged(_)
                | WindowEvent::Ime(_)
                | WindowEvent::Touch(_)
                | WindowEvent::PinchGesture { .. }
                | WindowEvent::PanGesture { .. }
                | WindowEvent::RotationGesture { .. }
                | WindowEvent::DoubleTapGesture { .. } => {}
                other => self.pass_to_egui(&other),
            }
            return;
        }
        self.pass_to_egui(&event);
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let (Grab::Locked, DeviceEvent::MouseMotion { delta }) = (self.grab, event) {
            self.motion.add(delta.0, delta.1);
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, event: Ev) {
        match event {
            Ev::Ui(ev) => self.ui_event(el, ev),
            Ev::Key { code, down } => {
                if self.grab != Grab::Off {
                    self.key(code, down);
                }
            }
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        self.flush_motion();
        #[cfg(target_os = "macos")]
        let locks_next = if self.grab != Grab::Off {
            if self.locks_checked.elapsed() >= LOCKS_EVERY {
                self.watch_locks();
            }
            Some(self.locks_checked + LOCKS_EVERY)
        } else {
            None
        };
        #[cfg(not(target_os = "macos"))]
        let locks_next: Option<Instant> = None;
        let next = match (self.next_repaint, locks_next) {
            (Some(t), _) if t <= Instant::now() => {
                self.next_repaint = None;
                self.request_redraw();
                locks_next
            }
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        el.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
    }
}

/// The keys Windows keeps for itself (the Windows key, Alt+Tab, Ctrl+Esc) go to the other
/// computer too while it has the keyboard: a low-level keyboard hook takes every key first and
/// hands it to the window. Ctrl+Alt+Del stays Windows' own (the button sends it over there).
#[cfg(windows)]
mod hook {
    use std::sync::Mutex;

    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, HC_ACTION, HHOOK, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, SetWindowsHookExW,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_SYSKEYDOWN,
    };
    use winit::event_loop::EventLoopProxy;
    use winit::keyboard::PhysicalKey;
    use winit::platform::scancode::PhysicalKeyExtScancode as _;

    use super::{Ev, winit};

    static SINK: Mutex<Option<EventLoopProxy<Ev>>> = Mutex::new(None);

    pub struct Hook(HHOOK);

    impl Hook {
        /// On the thread of the window's event loop, which runs the hook.
        pub fn install(proxy: EventLoopProxy<Ev>) -> Option<Hook> {
            *SINK.lock().unwrap() = Some(proxy);
            // SAFETY: the procedure is a plain function of this program, alive as long as it.
            let h = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(proc), GetModuleHandleW(std::ptr::null()), 0) };
            if h.is_null() {
                tracing::warn!("keyboard hook: {}", std::io::Error::last_os_error());
                *SINK.lock().unwrap() = None;
                return None;
            }
            Some(Hook(h))
        }
    }

    impl Drop for Hook {
        fn drop(&mut self) {
            *SINK.lock().unwrap() = None;
            // SAFETY: the hook this installed.
            unsafe { UnhookWindowsHookEx(self.0) };
        }
    }

    unsafe extern "system" fn proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION as i32 {
            // SAFETY: for HC_ACTION, `lparam` points to the key's KBDLLHOOKSTRUCT.
            let k = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            // Keys other programs (or rdesk's own host) type go through as they are.
            if k.flags & LLKHF_INJECTED == 0 {
                let scan = crate::keys::windows_scan_code(k.scanCode, k.flags & LLKHF_EXTENDED != 0);
                let down = matches!(wparam as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                if let PhysicalKey::Code(code) = PhysicalKey::from_scancode(scan)
                    && let Some(sink) = SINK.lock().unwrap().as_ref()
                    && sink.send_event(Ev::Key { code, down }).is_ok()
                {
                    return 1;
                }
            }
        }
        // SAFETY: passing the key on, as every hook must when it does not take it.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_sends_whole_pixels_and_keeps_the_rest() {
        let mut m = Motion::default();
        m.add(0.4, -0.4);
        assert!(m.take().is_empty());
        m.add(0.7, -0.7);
        assert_eq!(m.take(), [(1, -1)]);
        m.add(0.95, 0.0);
        assert_eq!(m.take(), [(1, 0)], "0.1 + 0.95");
        m.add(f64::NAN, 3.0);
        assert!(m.take().is_empty(), "a broken reading moves nothing");
        // A huge jump goes in pieces that fit the event.
        m.add(70000.0, -40000.0);
        let parts = m.take();
        assert_eq!(parts.iter().map(|p| i64::from(p.0)).sum::<i64>(), 70000);
        assert_eq!(parts.iter().map(|p| i64::from(p.1)).sum::<i64>(), -40000);
        assert_eq!(parts.len(), 3);
    }

    #[test]
    fn ctrl_alt_esc_takes_them_back() {
        let held = |keys: &[Key]| keys.iter().copied().collect::<BTreeSet<Key>>();
        assert!(is_release(&held(&[Key::ControlLeft, Key::AltLeft]), Key::Escape));
        assert!(is_release(&held(&[Key::ControlRight, Key::AltRight, Key::ShiftLeft]), Key::Escape));
        assert!(!is_release(&held(&[Key::ControlLeft]), Key::Escape), "Ctrl+Esc goes over");
        assert!(!is_release(&held(&[Key::AltLeft]), Key::Escape));
        assert!(!is_release(&held(&[Key::ControlLeft, Key::AltLeft]), Key::Delete));
    }

    #[test]
    fn old_hosts_and_view_only_access_are_refused_clearly() {
        assert_eq!(refusal("mac", Access::FULL, None, None), None, "not known yet");
        assert_eq!(refusal("mac", Access::FULL, None, Some(&[Feature::RelativeMouse])), None);
        let old = refusal("mac", Access::FULL, None, Some(&[Feature::MaxSize])).unwrap();
        assert!(old.contains("mac"), "{old}");
        assert!(refusal("mac", Access::VIEW, None, Some(&[Feature::RelativeMouse])).is_some());
        let no_input = Perms::of(&[Perm::Screen, Perm::Clipboard]);
        assert!(refusal("mac", Access::FULL, Some(no_input), Some(&[Feature::RelativeMouse])).is_some());
    }

    #[test]
    fn the_session_asks_for_no_picture_and_no_sound() {
        let entry = rdesk_common::config::HostEntry::default();
        let opts = ConnectOpts {
            name: "mac".into(),
            ask_password_in_ui: true,
            entry,
            id: [0; 32],
            machine: None,
            monitor: None,
            transport: Default::default(),
            net: Default::default(),
            clipboard: true,
            video: true,
            extensions: conn::Extensions { auto_quality: true, cursor_shape: true, ..Default::default() },
            device_key: None,
            audio: Some(Arc::new(|_| {})),
            group: false,
        };
        let o = connect_opts(opts);
        assert!(!o.video && o.audio.is_none() && !o.extensions.audio);
        assert!(!o.extensions.auto_quality && !o.extensions.cursor_shape && !o.extensions.cursor);
        assert!(o.clipboard, "the clipboard still goes both ways");
        assert!(o.extensions.wanted(), "the extensions stream says whether the host takes offsets");
    }
}
