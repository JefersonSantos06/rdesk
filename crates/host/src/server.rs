//! The listening host: accepts connections on its iroh endpoint (directly or through the
//! relay), authenticates them, and runs one session at a time (a new session replaces the
//! old one).

use std::net::{IpAddr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use rdesk_common::account::Registration;
use rdesk_common::auth::{self, AuthKind, FailureLimiter, HostAuthConfig, OpaqueServer, ResumeStore};
use rdesk_common::config::{self, DirectConfig, HostConfig, format_host_id};
use rdesk_common::ticket::{TicketPolicy, TicketUser};
use rdesk_common::transport::{self, Connection, HostIdentity, Incoming, IncomingAddr, Role, close};
use rdesk_common::uplink::{Uplink, Way};
use rdesk_common::{t, tf};
use rdesk_proto::{ClientMsg, HostInfo, HostMsg, MAX_CONTROL_MSG, Perm, expect_msg, write_msg};
use tokio::io::AsyncReadExt as _;
use tokio::sync::{Mutex, Semaphore, mpsc};

use crate::capture::Capturer;
use crate::control::{Ctl, HostState, Reporter, SessionInfo, VpnStatus};
use crate::input::Injector;
use crate::session::{self, Kind, Shared};

#[derive(Default, Clone)]
pub struct RunOpts {
    /// Overrides `port` from host.toml (0 = any free port).
    pub port: Option<u16>,
    pub fake_capture: bool,
    pub fake_input: bool,
    /// Started by the Windows service: stop when standard input closes, answer the app on
    /// the control pipe.
    pub agent: bool,
}

/// Sessions open now (for the update watcher of `run`, which has no `Server`).
static SESSIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Failed-login bookkeeping is per IP; connections through the relay share one bucket
/// (their client keys are throwaway, so per-key limits would be useless).
const RELAYED: IpAddr = IpAddr::V6(Ipv6Addr::UNSPECIFIED);

struct Current {
    conn: Connection,
    /// Its kept terminals go with it when it is ended here.
    session_id: rdesk_proto::SessionId,
    task: tokio::task::JoinHandle<()>,
    /// Who the server's ticket let in.
    user: Option<TicketUser>,
    /// The client's endpoint (it keeps it across its own reconnects).
    endpoint: [u8; 32],
    /// Endpoints of sessions this one (or the ones it replaced) took over from: their clients
    /// may not have heard it and keep reconnecting on their own; they must not take it back.
    displaced: Vec<[u8; 32]>,
}

/// Whether a new session (`new`) may take the computer over from the one there now (`old`);
/// `None` is a login without the server (this computer's own password or key), a person.
/// A person takes over from anyone; an AI agent only from itself (its old link half-dead): it
/// waits for a person, or another agent, to finish.
/// A keyboard-and-mouse group session, beside [`Current`] and the other members.
struct Member {
    conn: Connection,
    task: tokio::task::JoinHandle<()>,
    user: Option<TicketUser>,
    /// The client's endpoint: its group session coming back replaces this one.
    endpoint: [u8; 32],
    /// Whose keys and buttons its input is ([`crate::input::Owner`]).
    owner: crate::input::Owner,
    /// What the status shows of it.
    info: SessionInfo,
    /// Its audio streams open now (one stream's end must not hide a newer one).
    streams: OpenStreams,
}

/// How many streams of a kind a session has open: it is on while any is.
#[derive(Debug, Default)]
struct OpenStreams(u32);

impl OpenStreams {
    /// A stream started (`true`) or ended (`false`); whether any is open now.
    fn change(&mut self, started: bool) -> bool {
        self.0 = if started { self.0 + 1 } else { self.0.saturating_sub(1) };
        self.0 > 0
    }
}

/// A keyboard-and-mouse group session may join beside the computer's one session: not while
/// an AI agent works in it (`normal_alive`: that session has not ended).
/// Who may be in a keyboard-and-mouse group: people. An AI agent works alone, in the
/// computer's one session, never beside someone typing.
fn may_join_group(new: Option<&TicketUser>) -> bool {
    new.is_none_or(|u| u.agent.is_none())
}

fn group_admits(normal: Option<&TicketUser>, normal_alive: bool) -> bool {
    !(normal_alive && normal.is_some_and(|u| u.agent.is_some()))
}

fn may_take_over(old: Option<&TicketUser>, new: Option<&TicketUser>) -> bool {
    match new {
        Some(n) if n.agent.is_some() => old.is_some_and(|o| o.identity() == n.identity()),
        _ => true,
    }
}

/// Whether a session from endpoint `new_ep` may take the computer from the live one, which
/// is `old_user`'s and has displaced the endpoints in `displaced`. On top of
/// [`may_take_over`]: an endpoint that was taken over is a client reconnecting on its own (it
/// did not hear it), and a resumed session skips the question to the person at the computer,
/// so it may only come back in place of the same person.
fn admits(
    old_user: Option<&TicketUser>,
    displaced: &[[u8; 32]],
    new: Option<&TicketUser>,
    new_ep: &[u8; 32],
    resume: bool,
) -> bool {
    let same_person = match (old_user, new) {
        (Some(a), Some(b)) => a.identity() == b.identity(),
        (None, None) => true,
        _ => false,
    };
    !displaced.contains(new_ep) && (!resume || same_person) && may_take_over(old_user, new)
}

pub(crate) struct Server {
    reporter: Reporter,
    shared: Arc<Shared>,
    host_fp: [u8; 32],
    /// Registered with a server: tickets are required (and checked against revocations).
    pub(crate) ticket: Option<TicketPolicy>,
    require_local: bool,
    /// No screen to share ([`crate::capture::screenless`]; never with the test picture).
    screenless: bool,
    /// Direct access is on: who may log in with this computer's own password or key alone.
    direct: Option<DirectConfig>,
    /// Run by the Windows service: it installs released versions by itself.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) agent: bool,
    /// The networks this computer is on ("local network" includes them).
    local_nets: crate::localnet::LocalNets,
    /// Ask the sync loop to report now (a session started or ended).
    pub(crate) sync_now: tokio::sync::Notify,
    /// Sessions that started or ended, for the server's history (sent by the sync).
    pub(crate) records: std::sync::Mutex<Vec<rdesk_proto::api::AccessRecord>>,
    limiter: FailureLimiter,
    resume: ResumeStore,
    handshakes: Semaphore,
    current: Mutex<Option<Current>>,
    /// Keyboard-and-mouse group sessions. Locked after `current` when both are.
    group: Mutex<Vec<Member>>,
    /// The next group session's input owner (0 is the normal session's).
    next_owner: std::sync::atomic::AtomicU64,
}

impl Server {
    /// Direct access is on (the sync tells the server, so the owner sees it).
    pub(crate) fn direct_on(&self) -> bool {
        self.direct.is_some()
    }

    /// What AI agents may do here at most (`None`: refused), for the server to show.
    pub(crate) fn agents_cap(&self) -> Option<rdesk_proto::Perms> {
        self.shared.agents.get().ceiling().map(|p| p.intersect(self.shared.cfg.allow.ceiling()))
    }

    /// AI agents were turned on or off here (the server must hear of it).
    pub(crate) fn agents_changed(&self) -> &tokio::sync::Notify {
        &self.shared.agents.changed
    }

    /// Someone holds the computer's one session (group sessions do not count: they do not
    /// hold off updates or locking).
    pub(crate) async fn in_session(&self) -> bool {
        self.current.lock().await.as_ref().is_some_and(|c| c.conn.close_reason().is_none())
    }

    /// End the session if its user lost access (after a sync brought revocations).
    pub(crate) async fn enforce_revocations(&self) {
        let Some(policy) = &self.ticket else { return };
        let mut cur = self.current.lock().await;
        if let Some(c) = cur.as_ref()
            && let Some(u) = &c.user
            && policy.is_revoked(u)
        {
            if policy.removed() {
                self.reporter.event(
                    tf!(
                        "{}: this computer was removed from the server, session ended",
                        "{}: este computador foi removido do servidor, sessão encerrada",
                        u.email
                    ),
                    true,
                );
                c.conn.close(close::KICKED, b"this computer was removed from its rdesk server");
                *cur = None;
            } else {
                self.reporter.event(
                    tf!(
                        "{}: access removed on the server, session ended",
                        "{}: acesso removido no servidor, sessão encerrada",
                        u.email
                    ),
                    true,
                );
                c.conn.close(close::KICKED, b"your access to this computer was removed");
                self.shared.shells.close_session(&c.session_id);
                *cur = None;
            }
        }
        let mut list = self.group.lock().await;
        let before = list.len();
        list.retain(|m| {
            let Some(u) = m.user.as_ref().filter(|u| policy.is_revoked(u)) else { return true };
            self.reporter.event(
                tf!(
                    "{}: access removed on the server, keyboard-and-mouse group session ended",
                    "{}: acesso removido no servidor, sessão do grupo de teclado e mouse encerrada",
                    u.email
                ),
                true,
            );
            let reason: &[u8] = if policy.removed() {
                b"this computer was removed from its rdesk server"
            } else {
                b"your access to this computer was removed"
            };
            m.conn.close(close::KICKED, reason);
            false
        });
        if list.len() != before {
            self.show_group(&list);
        }
    }

    fn show_group(&self, list: &[Member]) {
        self.reporter.group(list.iter().map(|m| m.info.clone()).collect());
    }

    /// The group session of `owner` hears this computer's sound now (or no longer).
    async fn set_group_sound(&self, owner: crate::input::Owner, on: bool) {
        let mut list = self.group.lock().await;
        if let Some(m) = list.iter_mut().find(|m| m.owner == owner) {
            m.info.sound = m.streams.change(on);
        }
        self.show_group(&list);
    }

    /// A group session ended: off the list (a newer one may have replaced it already).
    async fn leave_group(&self, owner: crate::input::Owner) {
        let mut list = self.group.lock().await;
        list.retain(|m| m.owner != owner);
        self.show_group(&list);
    }

    /// Close every group session.
    async fn close_group(&self, code: transport::VarInt, reason: &[u8]) {
        let mut list = self.group.lock().await;
        for m in list.drain(..) {
            m.conn.close(code, reason);
        }
        self.show_group(&list);
    }
}

impl Shared {
    /// The group session of `owner` hears this computer's sound now (or no longer): the status
    /// shows it next to its name.
    pub(crate) async fn group_sound(&self, owner: crate::input::Owner, on: bool) {
        if let Some(server) = self.server.get().and_then(std::sync::Weak::upgrade) {
            server.set_group_sound(owner, on).await;
        }
    }
}

/// The registration, if it is for this host identity.
pub fn registration_for(host_fp: &[u8; 32]) -> Option<Registration> {
    Registration::load().filter(|r| r.endpoint_id == hex_id(host_fp))
}

fn hex_id(id: &[u8; 32]) -> String {
    format_host_id(id)
}

fn hex_bytes(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn load_auth_config(
    host_fp: [u8; 32],
    ticket: Option<TicketPolicy>,
    require_local: bool,
) -> Result<HostAuthConfig> {
    let keys_path = config::config_path(config::AUTHORIZED_KEYS)?;
    let authorized_keys = match std::fs::read_to_string(&keys_path) {
        Ok(t) => auth::parse_authorized_keys(&t)?.into_iter().map(|k| k.key_data().clone()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e).context("reading authorized_keys"),
    };
    let setup = std::fs::read(config::config_path(config::OPAQUE_SETUP)?).ok();
    let record = std::fs::read(config::config_path(config::OPAQUE_PASSWORD)?).ok();
    let opaque = match (setup, record) {
        (Some(s), Some(r)) => Some(OpaqueServer::from_bytes(&s, &r)?),
        _ => None,
    };
    Ok(HostAuthConfig {
        authorized_keys,
        opaque,
        host_fp,
        host_name: rdesk_common::local_hostname(),
        ticket,
        require_local,
        direct: false,
        // Set per connection, by the running host.
        screenless: false,
        ceiling: rdesk_proto::Perms::ALL,
        agents: None,
    })
}

#[cfg(windows)]
fn platform_init() {
    // Without this Windows virtualizes coordinates and capture sizes on scaled displays.
    crate::win::compat::set_dpi_aware();
}

#[cfg(not(windows))]
fn platform_init() {}

/// Run by the service as SYSTEM: files are read and written as the signed-in user.
fn files_as_user() -> bool {
    #[cfg(windows)]
    {
        crate::win::proc::is_system()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// The bar at the top of the screen while someone is connected.
#[cfg(windows)]
fn start_notice(reporter: &Reporter, ctl: mpsc::UnboundedSender<Ctl>) {
    crate::win::notice::start(move || {
        let _ = ctl.send(Ctl::Disconnect);
    });
    let reporter = reporter.clone();
    tokio::spawn(async move {
        let mut shown: Option<String> = None;
        loop {
            // A new terminal (or one as administrator) changes the text: the bar opens again.
            let st = reporter.snapshot();
            let one = st.session.map(|s| tf!("{} connected{}", "{} conectado{}", s.client, s.extras()));
            let group = (!st.group.is_empty()).then(|| {
                let names = st.group.iter().map(|s| s.group_label()).collect::<Vec<_>>().join(", ");
                tf!("Keyboard-and-mouse group: {names}", "Grupo de teclado e mouse: {names}")
            });
            let text = match (one, group) {
                (Some(one), Some(group)) => Some(format!("{one} · {group}")),
                (one, group) => one.or(group),
            };
            if text != shown {
                crate::win::notice::show(text.clone());
                shown = text;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    });
}

/// Run the host until Ctrl+C (the `rdesk host run` command).
pub async fn run(opts: RunOpts) -> Result<()> {
    let (ctl, rx) = mpsc::unbounded_channel();
    if opts.agent {
        // Started in safe mode by a session's request: the next boot is a normal one.
        crate::restart::leave_safe_mode();
        // The service closes our standard input to stop us.
        let ctl = ctl.clone();
        std::thread::spawn(move || {
            let mut buf = [0u8; 64];
            while matches!(std::io::Read::read(&mut std::io::stdin(), &mut buf), Ok(n) if n > 0) {}
            tracing::info!("the service asked the host to stop");
            let _ = ctl.send(Ctl::Stop);
        });
    }
    // Updated underneath (a package, the Windows service): stop when nobody is connected,
    // and whatever started us (systemd, the service) starts the new program.
    if let Ok(exe) = std::env::current_exe() {
        let ctl = ctl.clone();
        let written = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let first = written(&exe);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(60)).await;
                if first.is_some() && written(&exe) != first && SESSIONS.load(std::sync::atomic::Ordering::Relaxed) == 0
                {
                    tracing::info!("this program was updated: stopping so the new version starts");
                    let _ = ctl.send(Ctl::Stop);
                    return;
                }
            }
        });
    }
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            tracing::info!("shutting down");
            let _ = ctl.send(Ctl::Stop);
        }
    });
    serve(opts, Reporter::silent(), rx).await
}

/// Load the config, listen, and serve clients until told to stop.
pub async fn serve(opts: RunOpts, reporter: Reporter, mut outer: mpsc::UnboundedReceiver<Ctl>) -> Result<()> {
    platform_init();
    if cfg!(windows) && !opts.fake_input && !crate::elevation::is_elevated() {
        tracing::warn!("{}", crate::elevation::NOT_ELEVATED_HINT);
    }
    // Commands from the caller, the control pipe and the session notice.
    let (ctl_tx, mut ctl) = mpsc::unbounded_channel();
    {
        let tx = ctl_tx.clone();
        tokio::spawn(async move {
            while let Some(c) = outer.recv().await {
                if tx.send(c).is_err() {
                    return;
                }
            }
            // The controller went away: stop.
            let _ = tx.send(Ctl::Stop);
        });
    }
    if opts.agent {
        crate::ipc::serve(reporter.clone(), ctl_tx.clone());
    }
    #[cfg(windows)]
    if !opts.fake_capture {
        start_notice(&reporter, ctl_tx.clone());
    }
    // A fresh install (or a ready-made image's first boot) gets its own identity here.
    crate::admin::ensure_initialized()?;
    let mut cfg: HostConfig = config::load_toml(config::HOST_CONFIG)?;
    if let Some(p) = opts.port {
        cfg.port = p;
    }
    let identity = HostIdentity::load()?;
    let host_fp = identity.fingerprint();
    reporter.fingerprint(host_fp);
    // Registered: the server's relay with this computer's own token, and tickets required.
    let mut registration = registration_for(&host_fp);
    // Not registered but told which server to join: ask it, and wait for the approval.
    if registration.is_none()
        && let Some(e) = crate::enroll::settings(&cfg.enroll)
    {
        match crate::enroll::until_registered(&identity, &e, &reporter, &mut ctl).await? {
            Some(r) => registration = Some(r),
            None => {
                reporter.event(t!("Host stopped", "O host parou"), false);
                return Ok(());
            }
        }
    }
    let net = if registration.is_some() { config::host_network() } else { config::NetworkConfig::default() };
    let ticket = match &registration {
        Some(r) => Some(TicketPolicy {
            server_keys: std::sync::Arc::new(std::sync::RwLock::new(vec![r.server_key()?])),
            machine: host_fp,
            revoked: Default::default(),
        }),
        None => None,
    };
    reporter.registration(registration.as_ref().map(|r| Ok(tf!("{} on {}", "{} em {}", r.name, r.server_name))));

    let auth_cfg = load_auth_config(host_fp, ticket.clone(), cfg.require_local)?;
    let local = !auth_cfg.authorized_keys.is_empty() || auth_cfg.opaque.is_some();
    let direct = cfg.direct.is_on(ticket.is_some());
    if ticket.is_none() && !direct {
        bail!(t!(
            "direct access is off and this computer is not registered with a server: nobody could reach it",
            "o acesso direto está desligado e este computador não está cadastrado em um servidor: ninguém conseguiria acessá-lo"
        ));
    }
    if direct && ticket.is_some() {
        reporter.event(
            tf!(
                "Direct access is on: this computer's own password or key also open it from {}",
                "Acesso direto ligado: a senha ou chave deste computador também o abrem a partir de {}",
                cfg.direct.from.join(t!(" and ", " e "))
            ),
            false,
        );
    }
    if ticket.is_none() && !local {
        bail!(t!(
            "no way to log in yet: add this computer to your rdesk server (`rdesk host enroll`, or register it \
             in the app), or set a password",
            "ainda não há como entrar: adicione este computador ao seu servidor rdesk (`rdesk host enroll`, ou \
             cadastre-o no app), ou defina uma senha"
        ));
    }
    if ticket.is_some() && cfg.require_local && !local {
        bail!(t!(
            "the extra lock is on but this computer has no password or SSH key: set one, or turn it off",
            "o cadeado extra está ligado, mas este computador não tem senha nem chave SSH: defina uma ou desligue-o"
        ));
    }

    // The test picture is not this computer's screen: leave its desktop alone.
    let mut session_cfg = cfg.clone();
    if opts.fake_capture {
        session_cfg.hide_wallpaper = false;
    }
    let shared = Arc::new(Shared {
        capturer: Capturer::spawn(opts.fake_capture),
        injector: Injector::spawn(opts.fake_input),
        files_as_user: files_as_user(),
        reporter: reporter.clone(),
        shells: crate::shells::Shells::new(auth::RESUME_TTL, crate::shells::BACKLOG),
        agents: crate::agents::AgentsSwitch::new(session_cfg.agents, true),
        server: Default::default(),
        cfg: session_cfg,
    });
    match shared.capturer.monitors().await {
        Ok(m) if m.is_empty() && !opts.fake_capture && !crate::capture::screenless() => reporter.event(
            t!(
                "No monitor right now: sessions get the terminal, files and tunnels until one is connected",
                "Nenhuma tela agora: as sessões têm terminal, arquivos e túneis até uma ser ligada"
            ),
            true,
        ),
        Ok(m) => {
            for d in &m {
                tracing::info!(
                    "monitor {} \"{}\" {}x{} at {},{} scale {}{}",
                    d.info.id,
                    d.info.name,
                    d.info.width,
                    d.info.height,
                    d.info.x,
                    d.info.y,
                    d.info.scale,
                    if d.info.primary { " (primary)" } else { "" }
                );
            }
        }
        Err(e) => {
            reporter.event(tf!("Cannot list monitors yet: {e:#}", "Ainda não é possível listar as telas: {e:#}"), true)
        }
    }

    let server = Arc::new(Server {
        shared,
        host_fp,
        ticket,
        require_local: cfg.require_local,
        screenless: !opts.fake_capture && crate::capture::screenless(),
        direct: direct.then(|| cfg.direct.clone()),
        agent: opts.agent,
        local_nets: if direct { crate::localnet::LocalNets::watch() } else { Default::default() },
        sync_now: tokio::sync::Notify::new(),
        records: std::sync::Mutex::new(Vec::new()),
        limiter: FailureLimiter::default(),
        resume: ResumeStore::default(),
        handshakes: Semaphore::new(4),
        current: Mutex::new(None),
        group: Mutex::new(Vec::new()),
        next_owner: std::sync::atomic::AtomicU64::new(1),
        reporter: reporter.clone(),
    });

    let _ = server.shared.server.set(Arc::downgrade(&server));

    // The server stays within reach while a VPN has this computer's routes. Not essential:
    // without it the host works as the system routes it.
    let uplink = match (&registration, &net.relay) {
        (Some(reg), Some(relay)) if cfg.around_vpn => match Uplink::start(&[relay.clone(), reg.server.clone()]).await {
            Ok(u) => Some(Arc::new(u)),
            Err(e) => {
                tracing::warn!("no way around a VPN: {e:#}");
                None
            }
        },
        _ => None,
    };
    let role = Role::Host { port: cfg.port };
    let ep = transport::bind_via(Some(identity.secret_key()), &net, &cfg.transport, role, uplink.as_deref()).await?;
    // Announced on the local network (opt-in): others connect with the host ID alone.
    if server.direct.as_ref().is_some_and(|d| d.mdns) {
        match transport::local_discovery(&ep, true) {
            Ok(_) => {
                reporter.event(t!("Announced on the local network (mDNS)", "Anunciado na rede local (mDNS)"), false)
            }
            Err(e) => reporter.event(
                tf!("Could not announce on the local network: {e:#}", "Não foi possível anunciar na rede local: {e:#}"),
                true,
            ),
        }
    }
    // The system asks the person at the computer for what the host still needs.
    #[cfg(target_os = "macos")]
    crate::mac_permissions::request();
    let bound = ep.bound_sockets();
    tracing::info!("host {} listening on {:?}", format_host_id(&host_fp), bound);
    reporter.state(HostState::Listening(bound.clone()));
    let port = bound.first().map(|a| a.port()).unwrap_or_default();
    reporter.event(
        tf!("Host ready (direct connections on UDP {port})", "Host pronto (conexões diretas na porta UDP {port})"),
        false,
    );
    println!("rdesk host ready. ID: {}", format_host_id(&host_fp));
    // Every task given a clone of the endpoint: its sockets are released only once the last
    // clone is dropped, so stopping waits for these to end.
    let mut holders = Vec::new();
    {
        let (ep, net, reporter) = (ep.clone(), net.clone(), reporter.clone());
        holders.push(tokio::spawn(async move {
            let relay = net.relay.clone().unwrap_or_default();
            if transport::relay_url(&net).ok().flatten().is_none() {
                reporter.relay(None);
                reporter.event(
                    t!(
                        "Not registered with an rdesk server: reachable only by address (LAN)",
                        "Não cadastrado em um servidor rdesk: acessível só pelo endereço (rede local)"
                    ),
                    true,
                );
                return;
            }
            // For as long as the host runs: a relay lost later is said too, not only at start.
            let mut said = None;
            loop {
                let up = transport::relay_change(&ep, said, RELAY_GRACE).await;
                match &up {
                    Ok(()) => {
                        reporter.relay(Some(Ok(relay.clone())));
                        reporter.event(tf!("Connected to the relay {relay}", "Conectado ao relay {relay}"), false);
                    }
                    Err(e) => {
                        reporter.relay(Some(Err(e.clone())));
                        reporter.event(
                            tf!(
                                "Relay {relay}: {e} (direct connections still work)",
                                "Relay {relay}: {e} (conexões diretas continuam funcionando)"
                            ),
                            true,
                        );
                    }
                }
                said = Some(up.is_ok());
            }
        }));
    }
    if let Some(u) = &uplink {
        holders.push(tokio::spawn(report_vpn(u.watch(), reporter.clone())));
    }
    if let Some(reg) = registration {
        holders.push(tokio::spawn(crate::sync::run(reg, ep.clone(), server.clone(), reporter.clone(), uplink.clone())));
    }
    {
        let (ep, server) = (ep.clone(), server.clone());
        holders.push(tokio::spawn(async move {
            while let Some(incoming) = ep.accept().await {
                let server = server.clone();
                tokio::spawn(async move {
                    if let Err(e) = server.handle(incoming).await {
                        tracing::info!("connection ended: {e:#}");
                    }
                });
            }
        }));
    }

    // Anything but Disconnect (Stop, or the controller going away) ends the host.
    while let Some(Ctl::Disconnect) = ctl.recv().await {
        if let Some(cur) = server.current.lock().await.take() {
            reporter.event(t!("Session ended from this computer", "Sessão encerrada neste computador"), false);
            cur.conn.close(close::KICKED, b"the host ended the session");
            server.shared.shells.close_session(&cur.session_id);
        }
        if !server.group.lock().await.is_empty() {
            reporter.event(
                t!(
                    "Keyboard-and-mouse group ended from this computer",
                    "Grupo de teclado e mouse encerrado neste computador"
                ),
                false,
            );
        }
        server.close_group(close::KICKED, b"the host ended the session").await;
    }
    if let Some(cur) = server.current.lock().await.take() {
        cur.conn.close(close::SHUTDOWN, b"host shutting down");
    }
    server.close_group(close::SHUTDOWN, b"host shutting down").await;
    // The host stops, but not always its process (the app's own host): no shell outlives it.
    server.shared.shells.close_all();
    // Closes what is left gracefully, then releases the sockets: they stay bound until the last
    // clone of the endpoint is gone, and a host started right after this one (the app's own,
    // restarted) would find its port still in use.
    let _ = tokio::time::timeout(Duration::from_secs(3), ep.close()).await;
    for h in &holders {
        h.abort();
    }
    for h in holders {
        let _ = h.await;
    }
    drop(ep);
    reporter.event(t!("Host stopped", "O host parou"), false);
    Ok(())
}

/// After a dropped link, how long a session that wants the computer locked waits for the
/// client to come back before locking it.
const LOCK_GRACE: Duration = Duration::from_secs(30);

impl Server {
    /// Lock the computer after a session that asked for it: at once when it was left, after
    /// [`LOCK_GRACE`] when its link dropped (not if a session is going by then).
    fn lock_after(self: &Arc<Self>, how: session::End) {
        let delay = match how {
            session::End::Left => Duration::ZERO,
            session::End::Lost => LOCK_GRACE,
            session::End::Here => return,
        };
        let me = self.clone();
        tokio::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
                if me.in_session().await {
                    return;
                }
            }
            match tokio::task::spawn_blocking(crate::lock::lock).await {
                Ok(Ok(())) => me.reporter.event(
                    t!(
                        "This computer was locked as the session ended",
                        "Este computador foi bloqueado ao fim da sessão"
                    ),
                    false,
                ),
                Ok(Err(e)) => me.reporter.event(
                    tf!(
                        "Could not lock this computer as the session ended: {e:#}",
                        "Não foi possível bloquear este computador ao fim da sessão: {e:#}"
                    ),
                    true,
                ),
                Err(_) => {}
            }
        });
    }

    /// The monitors to offer a session. None now (no monitor connected, the display server
    /// gone or not answering) means no screen for that session: the terminal, files and
    /// tunnels still work, and the next session looks again.
    async fn screens(&self) -> Vec<crate::capture::MonitorDesc> {
        if self.screenless {
            return Vec::new();
        }
        let why = match self.shared.capturer.monitors().await {
            Ok(m) if !m.is_empty() => return m,
            Ok(_) => "no monitor connected".to_string(),
            Err(e) => format!("{e:#}"),
        };
        tracing::info!("no screen to show now ({why}): the session gets the terminal, files and tunnels");
        Vec::new()
    }

    async fn handle(self: Arc<Self>, incoming: Incoming) -> Result<()> {
        let (ip, peer, straight) = match incoming.remote_addr() {
            IncomingAddr::Ip(sa) => (sa.ip().to_canonical(), sa.ip().to_canonical().to_string(), true),
            IncomingAddr::Relay { endpoint_id, .. } => (RELAYED, format!("relay ({})", endpoint_id.fmt_short()), false),
            other => (RELAYED, format!("{other:?}"), false),
        };
        // Its own password or key alone: only straight from the local network or Tailscale.
        let direct = straight
            && self
                .direct
                .as_ref()
                .is_some_and(|d| d.allows(ip) || (d.from.iter().any(|c| c == "lan") && self.local_nets.contains(ip)));
        if self.ticket.is_none() && !direct {
            incoming.refuse();
            bail!("refused {peer}: without a server, only the local network or Tailscale may connect");
        }
        if let Err(wait) = self.limiter.check(ip) {
            incoming.refuse();
            bail!("refused {peer}: too many failed logins, retry in {}s", wait.as_secs() + 1);
        }
        let Ok(_permit) = self.handshakes.try_acquire() else {
            incoming.refuse();
            bail!("refused {peer}: too many concurrent handshakes");
        };

        let conn = incoming.await.with_context(|| format!("handshake with {peer}"))?;
        let ek = transport::exporter(&conn)?;
        let (mut w, mut r) = tokio::time::timeout(Duration::from_secs(10), conn.accept_bi())
            .await
            .context("client did not open the control stream")??;

        let first: ClientMsg = tokio::time::timeout(Duration::from_secs(10), expect_msg(&mut r, MAX_CONTROL_MSG))
            .await
            .context("client sent nothing on the control stream")??;
        if matches!(first, ClientMsg::Probe) {
            // Nothing about this computer is told before login (status comes from the server).
            let reason = "status checks are not answered; ask the rdesk server".to_string();
            write_msg(&mut w, &HostMsg::AuthFail { reason }).await?;
            let _ = w.finish();
            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
            return Ok(());
        }
        // Not a probe: hand the message back to the handshake as if it had not been read.
        let replay = rdesk_proto::encode(&first)?;

        let mut auth_cfg = load_auth_config(self.host_fp, self.ticket.clone(), self.require_local)?;
        auth_cfg.direct = direct;
        auth_cfg.ceiling = self.shared.cfg.allow.ceiling();
        auth_cfg.agents = self.shared.agents.get().ceiling();
        let monitors = self.screens().await;
        // No screen now: this session gets the terminal, files and tunnels, not a refusal.
        auth_cfg.screenless = monitors.is_empty();
        let peer_id = *conn.remote_id().as_bytes();
        let initial = session::pick_initial(&monitors).map(|m| m.info.id).unwrap_or(0);
        let info = HostInfo {
            hostname: rdesk_common::local_hostname(),
            os: std::env::consts::OS.to_string(),
            monitors: session::infos(&monitors),
            active_monitor: initial,
        };
        // 60 s leaves time for a 1Password approval / Touch ID prompt on the client.
        let res = {
            let mut r = std::io::Cursor::new(replay).chain(&mut r);
            tokio::time::timeout(
                Duration::from_secs(60),
                auth::host_handshake(&auth_cfg, &self.resume, &mut r, &mut w, ek, peer_id, || info),
            )
            .await
        };
        let authed = match res {
            Ok(Ok(a)) => a,
            Ok(Err(e)) => {
                self.limiter.failure(ip);
                // Perhaps the server rotated its key: ask it now rather than at the next poll.
                if format!("{e:#}").contains("not signed by this computer's rdesk server") {
                    self.sync_now.notify_one();
                }
                // Let the reason (already sent) reach the client before closing; it hangs up
                // as soon as it reads it.
                let _ = w.finish();
                let _ = tokio::time::timeout(Duration::from_secs(1), conn.closed()).await;
                conn.close(close::AUTH_FAILED, b"authentication failed");
                self.reporter.event(tf!("Failed login from {peer}: {e:#}", "Falha de login de {peer}: {e:#}"), true);
                bail!("{peer}: {e:#}");
            }
            Err(_) => {
                self.limiter.failure(ip);
                conn.close(close::AUTH_FAILED, b"authentication timed out");
                self.reporter.event(tf!("Login from {peer} timed out", "O login de {peer} expirou"), true);
                bail!("{peer}: authentication timed out");
            }
        };
        self.limiter.success(ip);
        drop(_permit);
        transport::raise_stream_limits(&conn);

        // One session at a time, and the newer one takes over ([`admits`]): the one there is
        // told who did. An AI agent waits for whoever is there to finish, and a client that was
        // taken over does not take the computer back by reconnecting on its own. Checked again
        // just before taking over: the question to the person at the computer can take a while.
        let who = match &authed.user {
            Some(u) => u.label(),
            None => authed.client_name.clone(),
        };
        let resume = matches!(authed.kind, AuthKind::Resume);
        // A keyboard-and-mouse group session lives beside the one session, never in its place.
        let group = conn.alpn() == rdesk_proto::ALPN_GROUP;
        let label_of =
            |old: &Current| old.user.as_ref().map(|a| a.label()).unwrap_or_else(|| t!("someone", "alguém").into());
        let in_the_way = |cur: &Option<Current>| {
            cur.as_ref()
                .filter(|old| !old.task.is_finished())
                .filter(|old| !admits(old.user.as_ref(), &old.displaced, authed.user.as_ref(), &peer_id, resume))
                .map(label_of)
        };
        let busy = |label: String| {
            let reason = tf!("in use by {}", "em uso por {}", label);
            self.reporter.event(
                tf!(
                    "{who} tried to connect while {} is connected",
                    "{who} tentou conectar enquanto {} está conectado",
                    label
                ),
                false,
            );
            conn.close(close::BUSY, reason.as_bytes());
            anyhow::anyhow!("{peer}: busy ({reason})")
        };
        let group_ok =
            |cur: &Option<Current>| cur.as_ref().is_none_or(|c| group_admits(c.user.as_ref(), !c.task.is_finished()));
        let agent_busy = || {
            let reason = t!("an AI agent is working here", "um agente de IA está trabalhando aqui");
            self.reporter.event(
                tf!(
                    "{who} tried to join the keyboard-and-mouse group while an AI agent works here",
                    "{who} tentou entrar no grupo de teclado e mouse enquanto um agente de IA trabalha aqui"
                ),
                false,
            );
            conn.close(close::BUSY, reason.as_bytes());
            anyhow::anyhow!("{peer}: busy ({reason})")
        };
        if group {
            if !may_join_group(authed.user.as_ref()) {
                conn.close(close::DENIED, b"AI agents do not join keyboard-and-mouse groups");
                self.reporter.event(
                    tf!(
                        "{who} (an AI agent) tried to join the keyboard-and-mouse group: refused",
                        "{who} (um agente de IA) tentou entrar no grupo de teclado e mouse: recusado"
                    ),
                    true,
                );
                bail!("{peer}: an AI agent may not join a keyboard-and-mouse group");
            }
            if !authed.perms.has(Perm::Input) {
                conn.close(close::DENIED, b"no keyboard and mouse");
                bail!("{peer}: a keyboard-and-mouse group session without keyboard and mouse");
            }
            if !group_ok(&*self.current.lock().await) {
                return Err(agent_busy());
            }
        } else if let Some(label) = in_the_way(&*self.current.lock().await) {
            return Err(busy(label));
        }
        // Asking the person at the computer: not for a reconnect. The server's ticket may
        // require it whatever this computer's setting: then nobody there, or no answer in
        // time, is a no.
        if !matches!(authed.kind, AuthKind::Resume) {
            let what = rdesk_common::i18n::perms_label(authed.perms);
            let mut consent = self.shared.cfg.consent.clone();
            if authed.user.as_ref().is_some_and(|u| u.ask) {
                consent.ask = true;
                consent.allow_on_timeout = false;
            }
            if !crate::consent::ask(&consent, &who, &what).await {
                conn.close(close::DENIED, b"declined at the computer");
                self.reporter.event(
                    tf!("Access by {who} declined at the computer", "Acesso de {who} recusado no computador"),
                    true,
                );
                bail!("{peer}: declined at the computer");
            }
        }
        let mut cur = self.current.lock().await;
        let mut displaced = Vec::new();
        let mut members = None;
        if group {
            if !group_ok(&cur) {
                return Err(agent_busy());
            }
            let mut list = self.group.lock().await;
            // The same client coming back (its link dropped, or it rejoined): it replaces itself.
            if let Some(i) = list.iter().position(|m| m.endpoint == peer_id) {
                let old = list.remove(i);
                if !old.task.is_finished() {
                    tracing::info!("group session from {peer} replaces its previous one");
                }
                old.conn.close(close::REPLACED, &transport::taken_over_reason(&who));
            }
            members = Some(list);
        } else if let Some(label) = in_the_way(&cur) {
            return Err(busy(label));
        } else if let Some(old) = cur.take() {
            tracing::info!("new session from {peer} replaces the previous one");
            if !old.task.is_finished() {
                displaced = old.displaced.clone();
                if old.endpoint != peer_id {
                    displaced.push(old.endpoint);
                }
                if old.session_id != authed.session_id {
                    let label = label_of(&old);
                    self.reporter
                        .event(tf!("{who} took over from {label}", "{who} assumiu no lugar de {label}"), false);
                }
            }
            old.conn.close(close::REPLACED, &transport::taken_over_reason(&who));
            let _ = tokio::time::timeout(Duration::from_secs(2), old.task).await;
            // Its terminals wait for it only when this is the same session coming back.
            if old.session_id != authed.session_id {
                self.shared.shells.close_session(&old.session_id);
            }
        }
        // An AI agent works alone: the group's sessions end (their clients know why).
        if !group && authed.user.as_ref().is_some_and(|u| u.agent.is_some()) {
            self.close_group(close::KICKED, b"agent").await;
        }
        let kind = if group {
            Kind::Group(self.next_owner.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
        } else {
            Kind::Normal
        };
        let method = match &authed.kind {
            AuthKind::PublicKey { fingerprint } => format!("key {fingerprint}"),
            AuthKind::Password => "password".to_string(),
            AuthKind::Resume => "reconnect".to_string(),
            AuthKind::Ticket { local: None } if authed.user.as_ref().is_some_and(|u| u.agent.is_some()) => {
                "server ticket (AI agent)".to_string()
            }
            AuthKind::Ticket { local: None } => "server ticket".to_string(),
            AuthKind::Ticket { local: Some(l) } => format!("server ticket + {l}"),
        };
        let method = if group { format!("{method}, keyboard-and-mouse group") } else { method };
        let user = authed.user.clone();
        let access = authed.access;
        let session_hex = hex_bytes(&authed.session_id);
        let record = |ended: Option<i64>, started: i64| rdesk_proto::api::AccessRecord {
            session: session_hex.clone(),
            user_id: user.as_ref().map(|u| u.user_id),
            who: match user.as_ref() {
                Some(u) => match &u.agent {
                    Some(a) => format!("AI agent {} ({})", a.name, u.email),
                    None => u.email.clone(),
                },
                None => authed.client_name.clone(),
            },
            client: authed.client_name.clone(),
            method: method.clone(),
            access: access.label(),
            started_at: started,
            ended_at: ended,
        };
        let started = unix_now();
        if !matches!(authed.kind, AuthKind::Resume) {
            self.records.lock().unwrap().push(record(None, started));
        }
        let end_record = record(Some(0), started);
        let client = match &user {
            Some(u) => format!("{} ({})", u.label(), authed.client_name),
            None => authed.client_name.clone(),
        };
        let info = SessionInfo {
            client,
            peer,
            method,
            since: SystemTime::now(),
            terminals: 0,
            admin_terminals: 0,
            sound: false,
        };
        if !matches!(authed.kind, AuthKind::Resume) {
            let text = if group {
                tf!(
                    "{} joined the keyboard-and-mouse group from {}",
                    "{} entrou no grupo de teclado e mouse de {}",
                    info.client,
                    info.peer
                )
            } else {
                tf!("{} connected from {} ({})", "{} conectado de {} ({})", info.client, info.peer, info.method)
            };
            self.reporter.event(text, false);
        }
        if !group {
            self.reporter.session(Some(info.clone()));
        }
        SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let shared = self.shared.clone();
        let reporter = self.reporter.clone();
        let c2 = conn.clone();
        let me = self.clone();
        if monitors.is_empty() && !self.screenless && !group {
            // A computer that has one, without it now: say why the picture is missing.
            let text = t!(
                "This computer shows no screen right now (no monitor connected, or its desktop is not running): \
                 the terminal, files and tunnels still work.",
                "Este computador está sem tela agora (nenhum monitor ligado, ou a área de trabalho não está \
                 rodando): o terminal, os arquivos e os túneis continuam funcionando."
            );
            let _ = write_msg(&mut w, &HostMsg::Notice { text: text.into() }).await;
        }
        let session_id = authed.session_id;
        let member_info = info.clone();
        let task = tokio::spawn(async move {
            let shells = shared.shells.clone();
            match session::run(c2, w, r, authed, shared, monitors, kind).await {
                Ok(ended) => {
                    // Left on purpose: its terminals end too (after a dropped link they wait).
                    if ended.how == session::End::Left {
                        shells.close_session(&session_id);
                    }
                    if ended.lock {
                        me.lock_after(ended.how);
                    }
                }
                Err(e) => tracing::warn!("session error: {e:#}"),
            }
            match kind {
                Kind::Normal => reporter.session_ended(&info.peer, info.since),
                Kind::Group(owner) => me.leave_group(owner).await,
            }
            SESSIONS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            me.records
                .lock()
                .unwrap()
                .push(rdesk_proto::api::AccessRecord { ended_at: Some(unix_now()), ..end_record });
            me.sync_now.notify_one();
        });
        match (members, kind) {
            (Some(mut list), Kind::Group(owner)) => {
                list.push(Member {
                    conn,
                    task,
                    user,
                    endpoint: peer_id,
                    owner,
                    info: member_info,
                    streams: OpenStreams::default(),
                });
                self.show_group(&list);
            }
            _ => *cur = Some(Current { conn, session_id, task, user, endpoint: peer_id, displaced }),
        }
        self.sync_now.notify_one();
        Ok(())
    }
}

/// The relay is said to be away only after this long (iroh gives one attempt 10 s).
const RELAY_GRACE: Duration = Duration::from_secs(12);

/// Tell the app and the log of events about a VPN that has the routes, and how it is dealt with.
async fn report_vpn(mut way: tokio::sync::watch::Receiver<Way>, reporter: Reporter) {
    let mut had = false;
    loop {
        let now = way.borrow_and_update().clone();
        reporter.vpn(now.vpn().map(|name| VpnStatus { name: name.into(), around: matches!(now, Way::Around(_)) }));
        match &now {
            Way::Around(a) => reporter.event(
                tf!(
                    "VPN on ({}): the server is reached outside it, on {}",
                    "VPN ligada ({}): o servidor é acessado por fora dela, por {}",
                    a.vpn,
                    a.card
                ),
                false,
            ),
            Way::Through(v) => reporter.event(
                tf!(
                    "VPN on ({v}) and it blocks what goes outside it: this computer may be out of reach",
                    "VPN ligada ({v}) e ela bloqueia o que sai por fora: este computador pode ficar inacessível"
                ),
                true,
            ),
            Way::Normal if had => reporter.event(t!("VPN off", "VPN desligada"), false),
            Way::Normal => {}
        }
        had = now != Way::Normal;
        if way.changed().await.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_old_stream_ending_keeps_a_newer_one_on() {
        let mut s = super::OpenStreams::default();
        assert!(s.change(true));
        // The listener turned it off and on: the new stream starts before the old one ends.
        assert!(s.change(true));
        assert!(s.change(false), "the old stream's end turned the sound off under the new one");
        assert!(!s.change(false));
        // A stray end never goes below none.
        assert!(!s.change(false));
        assert!(s.change(true));
    }

    use rdesk_proto::ticket::AgentMark;
    use rdesk_proto::{Access, Perms};

    use super::*;

    fn user(id: i64, agent: Option<i64>) -> TicketUser {
        TicketUser {
            user_id: id,
            email: format!("u{id}@example.com"),
            name: String::new(),
            issued_at: 0,
            expires_at: 0,
            access: Access::FULL,
            perms: Perms::ALL,
            ask: false,
            agent: agent.map(|a| AgentMark { id: a, name: format!("agent {a}") }),
        }
    }

    #[test]
    fn group_waits_for_an_agent() {
        assert!(!group_admits(Some(&user(1, Some(7))), true));
        // An agent's session that ended holds nothing.
        assert!(group_admits(Some(&user(1, Some(7))), false));
    }

    #[test]
    fn an_agent_does_not_join_a_group() {
        assert!(!may_join_group(Some(&user(1, Some(7)))));
        assert!(may_join_group(Some(&user(1, None))));
        assert!(may_join_group(None), "a login without the server (password, key)");
    }

    #[test]
    fn group_lives_beside_a_person() {
        assert!(group_admits(Some(&user(1, None)), true));
        assert!(group_admits(None, true), "a login without the server (password, key)");
        assert!(group_admits(None, false));
    }

    #[test]
    fn a_person_takes_over_from_another_person() {
        assert!(may_take_over(Some(&user(1, None)), Some(&user(2, None))));
    }

    #[test]
    fn a_person_takes_over_from_an_agent() {
        assert!(may_take_over(Some(&user(1, Some(7))), Some(&user(2, None))));
    }

    #[test]
    fn an_agent_does_not_take_over_from_another_agent() {
        assert!(!may_take_over(Some(&user(1, Some(7))), Some(&user(1, Some(8)))));
        assert!(!may_take_over(Some(&user(1, Some(7))), Some(&user(2, Some(8)))));
    }

    const OLD_EP: [u8; 32] = [1; 32];
    const NEW_EP: [u8; 32] = [2; 32];

    #[test]
    fn a_displaced_endpoint_does_not_take_the_computer_back() {
        // Bia's client lost the link before hearing she was replaced, and reconnects on its
        // own (same endpoint) while Ana is still there.
        assert!(!admits(Some(&user(2, None)), &[OLD_EP], Some(&user(1, None)), &OLD_EP, false));
        // A new connection of hers (a new endpoint) still takes over.
        assert!(admits(Some(&user(2, None)), &[OLD_EP], Some(&user(1, None)), &NEW_EP, false));
    }

    #[test]
    fn a_resume_takes_over_only_from_the_same_person() {
        assert!(!admits(Some(&user(2, None)), &[], Some(&user(1, None)), &NEW_EP, true));
        assert!(!admits(Some(&user(2, None)), &[], None, &NEW_EP, true));
        assert!(admits(Some(&user(1, None)), &[], Some(&user(1, None)), &NEW_EP, true));
        assert!(admits(None, &[], None, &NEW_EP, true));
    }

    #[test]
    fn admits_follows_who_may_take_over() {
        assert!(admits(Some(&user(1, None)), &[], Some(&user(2, None)), &NEW_EP, false));
        assert!(!admits(Some(&user(1, None)), &[], Some(&user(2, Some(8))), &NEW_EP, false));
    }

    #[test]
    fn an_agent_never_takes_a_person() {
        assert!(!may_take_over(Some(&user(1, None)), Some(&user(1, Some(7)))));
        assert!(!may_take_over(Some(&user(1, None)), Some(&user(2, Some(8)))));
    }

    #[test]
    fn same_agent_replaces_itself() {
        assert!(may_take_over(Some(&user(1, Some(7))), Some(&user(1, Some(7)))));
    }

    #[test]
    fn agent_never_takes_a_local_login() {
        assert!(!may_take_over(None, Some(&user(1, Some(7)))));
    }

    #[test]
    fn anyone_takes_over_a_local_login() {
        assert!(may_take_over(None, Some(&user(1, None))));
        assert!(may_take_over(None, None));
    }
}
