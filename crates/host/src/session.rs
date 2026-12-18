//! One authenticated client session: wires the QUIC streams to capture,
//! input, clipboard and files.

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use rdesk_common::auth::Authenticated;
use rdesk_common::clipboard::ClipboardSync;
use rdesk_common::config::HostConfig;
use rdesk_common::files;
use rdesk_common::transport;
use rdesk_common::{t, tf};
use rdesk_proto::{
    ClientMsg, EXT_REV, ExtClient, ExtHost, Feature, FileReq, FileResp, FrameAck, HostMsg, InputEvent, MAX_CONTROL_MSG,
    MAX_SMALL_MSG, MonitorInfo, Perm, Perms, ScreenRect, Side, StreamOpen, TermClient, expect_msg, read_msg, write_msg,
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use crate::capture::{Capturer, MonitorDesc};
use crate::input::{self, Injector, InputCmd};
use crate::power::KeepAwake;
use crate::video::{self, VideoSettings, VideoStats};

pub struct Shared {
    pub cfg: HostConfig,
    pub capturer: Capturer,
    pub injector: Injector,
    /// Run by the Windows service (as SYSTEM): files go through a helper started as the
    /// signed-in user (see `win::files`).
    pub files_as_user: bool,
    /// For "… opened a terminal" in the activity and on the session bar.
    pub reporter: crate::control::Reporter,
    /// Terminals that wait for their session to come back after a dropped link.
    pub shells: Arc<crate::shells::Shells>,
    /// This computer's own switch for AI agents, as it is now.
    pub agents: crate::agents::AgentsSwitch,
    /// The server these are shared by (set right after it is made), for what a session says
    /// about the group it is in ([`Shared::group_sound`]).
    pub(crate) server: std::sync::OnceLock<std::sync::Weak<crate::server::Server>>,
}

/// How a session ended: whether (and when) to lock the computer afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The client left (Disconnect, its window closed), or the host ended it for inactivity.
    Left,
    /// The link dropped: the client may be back in a moment.
    Lost,
    /// Ended here: replaced by a newer session, from the computer, the host stopping.
    Here,
}

/// What [`run`] tells the server when the session is over.
#[derive(Debug, Clone, Copy)]
pub struct Ended {
    pub how: End,
    /// Lock the computer (the session asked for it, or host.toml's `lock_on_end`).
    pub lock: bool,
}

/// When something last came from the client (keys, mouse, files, terminal, tunnels…), for
/// ending sessions left idle.
#[derive(Clone)]
struct Activity {
    start: Instant,
    last_ms: Arc<AtomicU64>,
}

impl Activity {
    fn new() -> Self {
        Self { start: Instant::now(), last_ms: Arc::new(AtomicU64::new(0)) }
    }

    fn touch(&self) {
        self.last_ms.store(self.start.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn idle(&self) -> Duration {
        self.start.elapsed().saturating_sub(Duration::from_millis(self.last_ms.load(Ordering::Relaxed)))
    }
}

/// A stream from the client whose data counts as activity.
struct Touching<R> {
    inner: R,
    activity: Activity,
}

impl<R: AsyncRead + Unpin> AsyncRead for Touching<R> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let r = Pin::new(&mut self.inner).poll_read(cx, buf);
        if matches!(r, Poll::Ready(Ok(()))) && buf.filled().len() > before {
            self.activity.touch();
        }
        r
    }
}

/// An AI agent's keys, clicks and typing, for the activity log (moving the pointer is not).
fn log_agent_input(reporter: &crate::control::Reporter, who: &str, ev: &InputEvent) {
    let what = match ev {
        InputEvent::Text { text } => {
            let text: String = text.chars().take(80).collect();
            tf!("typed {text:?}", "digitou {text:?}")
        }
        InputEvent::Key { key, down: true } => tf!("pressed {}", "pressionou {}", key.name()),
        InputEvent::MouseButton { button, down: true } => tf!("clicked ({button:?})", "clicou ({button:?})"),
        InputEvent::Scroll { .. } => t!("scrolled", "rolou").to_string(),
        _ => return,
    };
    reporter.event(format!("{who}: {what}"), false);
}

/// How long before ending an idle session it is told.
const IDLE_WARNING: Duration = Duration::from_secs(60);

pub fn pick_initial(monitors: &[MonitorDesc]) -> Option<&MonitorDesc> {
    monitors.iter().find(|m| m.info.primary).or_else(|| monitors.first())
}

pub fn infos(monitors: &[MonitorDesc]) -> Vec<MonitorInfo> {
    monitors.iter().map(|m| m.info.clone()).collect()
}

/// Where the pointer may go when moved by an offset.
fn screens(monitors: &[MonitorDesc]) -> Vec<crate::capture::InputRect> {
    monitors.iter().map(|m| m.input_rect).collect()
}

/// The same rectangles as [`screens`], as a group session is told them.
fn screen_rects(monitors: &[MonitorDesc]) -> Vec<ScreenRect> {
    screens(monitors).into_iter().map(|r| ScreenRect { x: r.x, y: r.y, w: r.w, h: r.h }).collect()
}

/// A group session hears at most one edge push per side this often.
const EDGE_PUSH_EVERY: Duration = Duration::from_millis(20);

/// How often a group session looks for monitors plugged in or out.
const SCREENS_EVERY: Duration = Duration::from_secs(2);

/// What a session is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The computer's one session ([`rdesk_proto::ALPN`]).
    Normal,
    /// A keyboard-and-mouse group session ([`rdesk_proto::ALPN_GROUP`]), its input kept apart
    /// as this owner's.
    Group(input::Owner),
}

/// All a group session may do, at most: type, point, share the clipboard and hear the computer.
pub const GROUP_PERMS: Perms = Perms::of(&[Perm::Input, Perm::Clipboard, Perm::Audio]);

pub async fn run(
    conn: transport::Connection,
    mut ctrl_w: transport::SendStream,
    mut ctrl_r: transport::RecvStream,
    auth: Authenticated,
    shared: Arc<Shared>,
    monitors: Vec<MonitorDesc>,
    kind: Kind,
) -> Result<Ended> {
    let peer = transport::describe_peer(&conn);
    // What the login was given, less what this computer allows ([allow]) and, on a computer
    // with no screen now, what needs one: each thing a session does checks its permission.
    // A group session only types, points, shares the clipboard and may hear the computer.
    let perms = match kind {
        Kind::Normal => auth.perms,
        Kind::Group(_) => auth.perms.intersect(GROUP_PERMS),
    };
    let access = match kind {
        Kind::Normal => auth.access,
        Kind::Group(_) => perms.access(),
    };
    let from_user = auth.user.as_ref().map(|u| u.user_id);
    let (owner, group) = match kind {
        Kind::Normal => (input::NORMAL, false),
        Kind::Group(o) => (o, true),
    };
    let tunnels = perms.has(Perm::Tunnel);
    let activity = Activity::new();
    // Lock the computer when it ends: this computer's setting, or the client's wish.
    let lock_on_end = Arc::new(AtomicBool::new(shared.cfg.lock_on_end && access.screen && crate::lock::supported()));
    let ended_idle = Arc::new(AtomicBool::new(false));
    let files_as_user = shared.files_as_user;
    let reporter = shared.reporter.clone();
    let who = match &auth.user {
        Some(u) => u.label(),
        None => auth.client_name.clone(),
    };
    // What an AI agent does goes to the activity log, each thing it does.
    let agent = auth.user.as_ref().is_some_and(|u| u.agent.is_some());
    tracing::info!(
        "session {} started: {} ({:?}, {}) from {peer}",
        hex(&auth.session_id),
        auth.client_name,
        auth.kind,
        access.label()
    );
    transport::log_paths(&conn, "client");
    let _awake = KeepAwake::start();
    let injector = shared.injector.clone();
    injector.event_from(owner, InputEvent::ReleaseAll);

    // A terminal- or files-only session (or a computer without a screen) needs no monitor.
    let initial = match pick_initial(&monitors) {
        Some(m) => Some(m.clone()),
        None if access.screen => return Err(anyhow!("no monitors")),
        None => None,
    };
    // The shown screen is the normal session's (a group session moves by offsets).
    if let Some(m) = initial.as_ref().filter(|_| !group) {
        injector.send(InputCmd::Monitor(m.input_rect));
    }
    injector.send(InputCmd::Screens(screens(&monitors)));
    let initial_id = initial.as_ref().map(|m| m.info.id).unwrap_or(0);
    // The screens, for a group session's extensions stream (again when they change).
    let screens_tx = Arc::new(watch::channel(screen_rects(&monitors)).0);
    let monitors = Arc::new(tokio::sync::Mutex::new(monitors));

    let (settings_tx, settings_rx) = watch::channel(VideoSettings {
        monitor: initial_id,
        max_fps: shared.cfg.max_fps,
        jpeg_quality: shared.cfg.jpeg_quality,
        epoch: 0,
        max_size: (0, 0),
        auto: false,
    });
    let settings_tx = Arc::new(settings_tx);
    let (ack_tx, ack_rx) = mpsc::unbounded_channel::<u64>();
    // The picture starts when the client opens its acks stream: a client that only wants a
    // terminal (or files) leaves it closed, and the screen is never captured.
    let acks_opened = Arc::new(tokio::sync::Notify::new());
    // Which frame format the acks stream asked for (`None`: the first).
    let video_caps = Arc::new(std::sync::Mutex::new(None::<rdesk_proto::VideoCaps>));
    // What automatic quality chose, for the extensions stream to pass on.
    let (report_tx, report_rx) = watch::channel((0u8, 0u8, 0u8));
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<HostMsg>();
    let stats = Arc::new(std::sync::Mutex::new(VideoStats { frames: 0, bytes: 0 }));

    // The clipboard goes both ways.
    // Images copied here, for the extensions stream once the client asks for them.
    let (img_tx, img_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let clip_images = Arc::new(std::sync::Mutex::new(Some(img_rx)));
    let clipboard = if shared.cfg.clipboard && perms.has(Perm::Clipboard) {
        let (clip_tx, mut clip_rx) = mpsc::unbounded_channel::<String>();
        let sync = ClipboardSync::spawn(clip_tx, Some(img_tx)).map(Arc::new);
        let out = out_tx.clone();
        tokio::spawn(async move {
            while let Some(text) = clip_rx.recv().await {
                if out.send(HostMsg::Clipboard { text }).is_err() {
                    break;
                }
            }
        });
        sync
    } else {
        None
    };

    let mut tasks: JoinSet<Result<&'static str>> = JoinSet::new();

    // Control writer.
    tasks.spawn(async move {
        while let Some(m) = out_rx.recv().await {
            write_msg(&mut ctrl_w, &m).await?;
        }
        Ok("control writer")
    });

    // Control reader.
    {
        let out = out_tx.clone();
        let injector = injector.clone();
        let monitors = monitors.clone();
        let capturer = shared.capturer.clone();
        let settings_tx = settings_tx.clone();
        let screens_tx = screens_tx.clone();
        let clipboard = clipboard.clone();
        let activity = activity.clone();
        let (reporter, who) = (reporter.clone(), who.clone());
        tasks.spawn(async move {
            loop {
                let Some(msg) = read_msg::<_, ClientMsg>(&mut ctrl_r, MAX_CONTROL_MSG).await? else {
                    return Ok("control closed");
                };
                if !matches!(msg, ClientMsg::Ping { .. }) {
                    activity.touch();
                }
                match msg {
                    ClientMsg::Ping { t_us } => {
                        let _ = out.send(HostMsg::Pong { t_us });
                    }
                    ClientMsg::SelectMonitor { id } => {
                        let mut list = monitors.lock().await;
                        if !list.iter().any(|m| m.info.id == id)
                            && let Ok(fresh) = capturer.monitors().await
                        {
                            *list = fresh;
                            injector.send(InputCmd::Screens(screens(&list)));
                            screens_tx.send_replace(screen_rects(&list));
                        }
                        if let Some(m) = list.iter().find(|m| m.info.id == id) {
                            if !group {
                                injector.send(InputCmd::Monitor(m.input_rect));
                            }
                            settings_tx.send_modify(|s| s.monitor = id);
                            let _ = out.send(HostMsg::Monitors { monitors: infos(&list), active: id });
                        } else {
                            let _ = out.send(HostMsg::Notice {
                                text: tf!("monitor {id} not found", "tela {id} não encontrada"),
                            });
                        }
                    }
                    ClientMsg::SetQuality { max_fps, jpeg_quality } => {
                        settings_tx.send_modify(|s| {
                            s.max_fps = max_fps.clamp(1, 60);
                            s.jpeg_quality = jpeg_quality.clamp(10, 100);
                        });
                    }
                    ClientMsg::RequestFullFrame => settings_tx.send_modify(|s| s.epoch += 1),
                    ClientMsg::Clipboard { text } => {
                        if let Some(c) = &clipboard {
                            c.set(text);
                        }
                    }
                    // Browsing is for copying files from it.
                    ClientMsg::ListDir { req, path } if !perms.has(Perm::Download) => {
                        let result = Err(t!(
                            "this session may not copy files from this computer",
                            "esta sessão não pode copiar arquivos deste computador"
                        )
                        .to_string());
                        let _ = out.send(HostMsg::DirListing { req, path, result });
                    }
                    ClientMsg::ListDir { req, path } => {
                        if agent {
                            reporter.event(tf!("{who} listed {path}", "{who} listou {path}"), false);
                        }
                        let out = out.clone();
                        tokio::spawn(async move {
                            let listed =
                                if files_as_user { list_as_user(&path).await } else { files::list_dir(&path).await };
                            let (path, result) = match listed {
                                Ok((p, entries)) => (p, Ok(entries)),
                                Err(e) => (path, Err(e)),
                            };
                            let _ = out.send(HostMsg::DirListing { req, path, result });
                        });
                    }
                    other => return Err(anyhow!("unexpected message after auth: {other:?}")),
                }
            }
        });
    }

    // A group session: monitors plugged in or out change where its pointer may go.
    if group {
        let (monitors, injector, screens_tx) = (monitors.clone(), injector.clone(), screens_tx.clone());
        let capturer = shared.capturer.clone();
        tasks.spawn(async move {
            loop {
                tokio::time::sleep(SCREENS_EVERY).await;
                let Ok(fresh) = capturer.monitors().await else { continue };
                let mut list = monitors.lock().await;
                if screens(&fresh) != screens(&list) {
                    *list = fresh;
                    injector.send(InputCmd::Screens(screens(&list)));
                    screens_tx.send_replace(screen_rects(&list));
                }
            }
        });
    }

    // Tell the remote user when the host cannot deliver their input (e.g. UIPI on Windows).
    {
        let mut problems = injector.subscribe();
        let out = out_tx.clone();
        tasks.spawn(async move {
            loop {
                match problems.recv().await {
                    Ok(text) => {
                        let _ = out.send(HostMsg::Notice { text });
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    // The injector lives as long as the host; never end the session over this.
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
                }
            }
        });
    }

    // Client-opened unidirectional streams: input and acks.
    {
        let conn = conn.clone();
        let injector = injector.clone();
        let acks_opened = acks_opened.clone();
        let video_caps = video_caps.clone();
        let activity = activity.clone();
        let (reporter, who) = (reporter.clone(), who.clone());
        tasks.spawn(async move {
            loop {
                let mut s = match conn.accept_uni().await {
                    Ok(s) => s,
                    Err(_) => return Ok("uni acceptor"),
                };
                let injector = injector.clone();
                let ack_tx = ack_tx.clone();
                let acks_opened = acks_opened.clone();
                let video_caps = video_caps.clone();
                let activity = activity.clone();
                let (reporter, who) = (reporter.clone(), who.clone());
                tokio::spawn(async move {
                    let r: Result<()> = async {
                        match expect_msg::<_, StreamOpen>(&mut s, MAX_SMALL_MSG).await? {
                            StreamOpen::Input => {
                                while let Some(ev) = read_msg::<_, InputEvent>(&mut s, MAX_SMALL_MSG).await? {
                                    activity.touch();
                                    if agent && perms.has(Perm::Input) {
                                        log_agent_input(&reporter, &who, &ev);
                                    }
                                    // The group's pointer leaves this computer with a ReleaseAll.
                                    if group && ev == InputEvent::ReleaseAll {
                                        reporter.group_pointer(false);
                                    }
                                    // View-only sessions: everything is read and dropped.
                                    if perms.has(Perm::Input) {
                                        injector.event_from(owner, ev);
                                    }
                                }
                            }
                            StreamOpen::Acks | StreamOpen::Acks2(_) if group => {
                                return Err(anyhow!("a keyboard-and-mouse group session has no picture"));
                            }
                            open @ (StreamOpen::Acks | StreamOpen::Acks2(_)) => {
                                if let StreamOpen::Acks2(caps) = open {
                                    *video_caps.lock().unwrap() = Some(caps);
                                }
                                if agent {
                                    reporter.event(tf!("{who} looks at the screen", "{who} vê a tela"), false);
                                }
                                acks_opened.notify_one();
                                while let Some(a) = read_msg::<_, FrameAck>(&mut s, MAX_SMALL_MSG).await? {
                                    let _ = ack_tx.send(a.frame_id);
                                }
                            }
                            _ => {
                                return Err(anyhow!("file, terminal and extension streams must be bidirectional"));
                            }
                        }
                        Ok(())
                    }
                    .await;
                    if let Err(e) = r {
                        tracing::debug!("uni stream ended: {e:#}");
                    }
                });
            }
        });
    }

    // Client-opened bidirectional streams: file transfers, terminals, extensions.
    {
        let conn = conn.clone();
        let injector = injector.clone();
        let settings_tx = settings_tx.clone();
        let (clipboard, clip_images) = (clipboard.clone(), clip_images.clone());
        let capturer = shared.capturer.clone();
        let inbox = shared.cfg.inbox_dir();
        let chosen_inbox = shared.cfg.inbox_dir.clone();
        // Administrator rights in a terminal: a permission of its own.
        let admin_refused = if !shared.cfg.admin_terminal {
            Some(t!(
                "this computer does not allow a terminal as administrator",
                "este computador não permite um terminal como administrador"
            ))
        } else if !perms.has(Perm::AdminTerminal) || !perms.has(Perm::Terminal) {
            Some(t!(
                "your access does not include a terminal as administrator",
                "seu acesso não inclui um terminal como administrador"
            ))
        } else {
            None
        };
        let (activity, lock_on_end) = (activity.clone(), lock_on_end.clone());
        let (shells, session_id) = (shared.shells.clone(), auth.session_id);
        let (reporter, who) = (reporter.clone(), who.clone());
        // Turning AI agents on or off here: a person who could do it by hand.
        let switch = (!group && crate::agents::may_switch(agent, perms)).then(|| shared.clone());
        let screens_tx = screens_tx.clone();
        // A group session says, in the status, when it hears the computer.
        let hearing = group.then(|| (shared.clone(), owner));
        tasks.spawn(async move {
            loop {
                let (mut w, r) = match conn.accept_bi().await {
                    Ok(s) => s,
                    Err(_) => return Ok("bi acceptor"),
                };
                // Files, terminals and tunnels going through count as activity.
                activity.touch();
                let mut r = Touching { inner: r, activity: activity.clone() };
                let lock_on_end = lock_on_end.clone();
                let (inbox, chosen_inbox) = (inbox.clone(), chosen_inbox.clone());
                let (reporter, who) = (reporter.clone(), who.clone());
                let (injector, settings_tx) = (injector.clone(), settings_tx.clone());
                let (report_rx, capturer) = (report_rx.clone(), capturer.clone());
                let (clipboard, clip_images) = (clipboard.clone(), clip_images.clone());
                let (shells, switch) = (shells.clone(), switch.clone());
                let hearing = hearing.clone();
                let screens = screens_tx.subscribe();
                tokio::spawn(async move {
                    let res: Result<()> = async {
                        match expect_msg::<_, StreamOpen>(&mut r, MAX_SMALL_MSG).await? {
                            StreamOpen::File => {
                                let req = expect_msg::<_, FileReq>(&mut r, MAX_CONTROL_MSG).await?;
                                let refused = match &req {
                                    FileReq::Push { .. } | FileReq::PushTo { .. } if !perms.has(Perm::Upload) => {
                                        Some(t!(
                                            "this session may not send files to this computer",
                                            "esta sessão não pode enviar arquivos para este computador"
                                        ))
                                    }
                                    FileReq::Pull { .. } if !perms.has(Perm::Download) => Some(t!(
                                        "this session may not copy files from this computer",
                                        "esta sessão não pode copiar arquivos deste computador"
                                    )),
                                    _ => None,
                                };
                                if agent {
                                    let what = match &req {
                                        FileReq::Push { name, .. } => {
                                            tf!("sent the file {name}", "enviou o arquivo {name}")
                                        }
                                        FileReq::PushTo { path, .. } => tf!("wrote {path}", "gravou {path}"),
                                        FileReq::Pull { path, .. } => tf!("copied {path}", "copiou {path}"),
                                    };
                                    let refused = if refused.is_some() { t!(" (refused)", " (recusado)") } else { "" };
                                    reporter.event(format!("{who}: {what}{refused}"), false);
                                }
                                if let Some(reason) = refused {
                                    write_msg(&mut w, &FileResp::Reject { reason: reason.into() }).await?;
                                    Ok(())
                                } else if files_as_user {
                                    serve_as_user(req, &mut r, &mut w, chosen_inbox.as_deref()).await
                                } else {
                                    files::serve_req(req, &mut r, &mut w, &inbox).await
                                }
                            }
                            StreamOpen::Terminal if !access.terminal => {
                                let reason = t!(
                                    "this session may not open a terminal",
                                    "esta sessão não pode abrir um terminal"
                                )
                                .to_string();
                                write_msg(&mut w, &rdesk_proto::TermHost::Error(reason)).await?;
                                Ok(())
                            }
                            StreamOpen::Terminal => {
                                let first = expect_msg::<_, TermClient>(&mut r, MAX_SMALL_MSG).await?;
                                let count = |d: i32, admin: bool| reporter.terminal(d, admin);
                                // Back to a shell kept from before the link dropped.
                                if let TermClient::Reattach { id, seen, cols, rows } = first {
                                    return shells
                                        .reattach(
                                            session_id,
                                            id,
                                            seen,
                                            (cols, rows),
                                            admin_refused,
                                            &count,
                                            &mut r,
                                            &mut w,
                                        )
                                        .await;
                                }
                                // A command without a terminal: what it runs goes to the log.
                                if let TermClient::Exec { command, .. } = &first {
                                    let line: String = command.chars().take(300).collect();
                                    reporter.event(tf!("{who} ran: {line}", "{who} executou: {line}"), false);
                                    return if files_as_user {
                                        terminal_as_user(first, &mut r, &mut w).await
                                    } else {
                                        crate::terminal::serve_from(first, &mut r, &mut w).await
                                    };
                                }
                                let admin = first.start().is_some_and(|s| s.2);
                                if admin && let Some(why) = admin_refused {
                                    write_msg(&mut w, &rdesk_proto::TermHost::Error(why.into())).await?;
                                    return Ok(());
                                }
                                let what = if admin {
                                    t!("a terminal as administrator", "um terminal como administrador")
                                } else {
                                    t!("a terminal", "um terminal")
                                };
                                reporter.event(tf!("{who} opened {what}", "{who} abriu {what}"), false);
                                if let TermClient::StartKept { cols, rows, admin } = first {
                                    let plain = if admin {
                                        TermClient::StartAdmin { cols, rows }
                                    } else {
                                        TermClient::Start { cols, rows }
                                    };
                                    let backend = if files_as_user {
                                        terminal_backend_as_user(plain).await
                                    } else {
                                        Ok(crate::shells::Backend::local(plain))
                                    };
                                    return match backend {
                                        Ok(b) => shells.start(session_id, admin, b, &count, &mut r, &mut w).await,
                                        Err(e) => {
                                            write_msg(&mut w, &rdesk_proto::TermHost::Error(format!("{e:#}"))).await?;
                                            Ok(())
                                        }
                                    };
                                }
                                reporter.terminal(1, admin);
                                let r2 = if files_as_user {
                                    terminal_as_user(first, &mut r, &mut w).await
                                } else {
                                    crate::terminal::serve_from(first, &mut r, &mut w).await
                                };
                                reporter.terminal(-1, admin);
                                r2
                            }
                            StreamOpen::Audio => {
                                let heard =
                                    hearing.map(|(shared, owner)| (shared, owner, reporter.clone(), who.clone()));
                                serve_audio(&mut r, &mut w, perms.has(Perm::Audio), heard).await
                            }
                            StreamOpen::Tunnel => {
                                crate::tunnel::serve(&mut r, &mut w, tunnels, |to| {
                                    reporter.event(
                                        tf!("{who} opened a tunnel to {to}", "{who} abriu um túnel para {to}"),
                                        false,
                                    )
                                })
                                .await
                            }
                            StreamOpen::Extensions => {
                                let ext = ExtCtx {
                                    settings: &settings_tx,
                                    injector,
                                    perms,
                                    report: report_rx,
                                    capturer,
                                    clipboard,
                                    clip_images,
                                    who: who.clone(),
                                    from_user,
                                    lock_on_end,
                                    switch,
                                    reporter: reporter.clone(),
                                    group,
                                    owner,
                                    screens,
                                };
                                serve_extensions(&mut r, &mut w, ext).await
                            }
                            other => Err(anyhow!("unexpected bidirectional stream {other:?}")),
                        }
                    }
                    .await;
                    match res {
                        Ok(()) => {
                            let _ = w.finish();
                        }
                        Err(e) => tracing::warn!("file transfer, terminal or extensions stream failed: {e:#}"),
                    }
                });
            }
        });
    }

    // Video (not for files-only sessions), once the client wants the picture.
    if access.screen {
        let conn = conn.clone();
        let capturer = shared.capturer.clone();
        let stats = stats.clone();
        let hide_wallpaper = shared.cfg.hide_wallpaper;
        tasks.spawn(async move {
            acks_opened.notified().await;
            // No wallpaper while the picture goes (back when this task ends with the session).
            let _wallpaper = hide_wallpaper.then(crate::wallpaper::Hidden::start);
            let caps = *video_caps.lock().unwrap();
            let opts = video::VideoOpts { caps, report: Some(report_tx) };
            video::run(conn, capturer, settings_rx, ack_rx, stats, opts).await?;
            Ok("video")
        });
    }

    // Periodic log line.
    {
        let stats = stats.clone();
        let conn = conn.clone();
        tasks.spawn(async move {
            let mut last = (0u64, 0u64);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
                    _ = conn.closed() => return Ok("stats"),
                }
                let s = stats.lock().unwrap();
                let (df, db) = (s.frames - last.0, s.bytes - last.1);
                last = (s.frames, s.bytes);
                tracing::info!(
                    "video: {:.1} fps, {:.0} kbit/s, rtt {} ms",
                    df as f64 / 30.0,
                    db as f64 * 8.0 / 30.0 / 1000.0,
                    transport::rtt(&conn).as_millis()
                );
            }
        });
    }

    // Ending the session after a while with nothing from it (a minute's warning first).
    if shared.cfg.idle_minutes > 0 {
        let limit = Duration::from_secs(u64::from(shared.cfg.idle_minutes) * 60);
        let (conn, out, activity, ended_idle) = (conn.clone(), out_tx.clone(), activity.clone(), ended_idle.clone());
        let minutes = shared.cfg.idle_minutes;
        tasks.spawn(async move {
            let mut warned = false;
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                let idle = activity.idle();
                if idle >= limit {
                    tracing::info!("no activity for {minutes} min: ending the session");
                    ended_idle.store(true, Ordering::Release);
                    conn.close(transport::close::KICKED, IDLE_REASON);
                    return Ok("idle");
                }
                if idle + IDLE_WARNING >= limit {
                    if !warned {
                        warned = true;
                        let text = t!(
                            "Nothing has come from you for a while: this session ends in a minute unless you use it.",
                            "Nada veio de você há um tempo: esta sessão termina em um minuto se você não usá-la."
                        );
                        let _ = out.send(HostMsg::Notice { text: text.into() });
                    }
                } else {
                    warned = false;
                }
            }
        });
    }

    // Tell the client what it can choose from.
    if access.screen {
        let list = monitors.lock().await;
        let _ = out_tx.send(HostMsg::Monitors { monitors: infos(&list), active: initial_id });
    }

    // The session lives as long as the connection; the first task to finish ends it.
    let reason = tokio::select! {
        r = tasks.join_next() => match r {
            Some(Ok(Ok(what))) => what.to_string(),
            Some(Ok(Err(e))) => format!("error: {e:#}"),
            Some(Err(e)) => format!("task panicked: {e}"),
            None => "no tasks".into(),
        },
        _ = conn.closed() => "connection closed".into(),
    };
    tasks.abort_all();
    injector.event_from(owner, InputEvent::ReleaseAll);
    if group {
        reporter.group_pointer(false);
    }
    // The client's own close may come just after its streams end.
    let close = match conn.close_reason() {
        Some(r) => Some(r),
        None => tokio::time::timeout(Duration::from_secs(2), conn.closed()).await.ok(),
    };
    tracing::info!(
        "session {} ended ({reason}); connection: {}",
        hex(&auth.session_id),
        if close.is_some() { transport::close_summary(&conn) } else { "still open".into() }
    );
    let how = if ended_idle.load(Ordering::Acquire) {
        End::Left
    } else {
        match close {
            Some(transport::ConnectionError::ApplicationClosed(_)) => End::Left,
            Some(transport::ConnectionError::LocallyClosed) => End::Here,
            _ => End::Lost,
        }
    };
    Ok(Ended { how, lock: lock_on_end.load(Ordering::Acquire) })
}

/// The close reason of a session ended for inactivity (with [`transport::close::KICKED`]: the
/// client does not reconnect, and says why).
pub const IDLE_REASON: &[u8] = b"idle";

/// How often the pointer is looked at while the client follows it.
const POINTER_EVERY: std::time::Duration = std::time::Duration::from_millis(33);

/// A group session hearing the computer: where the status shows it, and who to name in the log.
type Hearing = (Arc<Shared>, input::Owner, crate::control::Reporter, String);

/// The computer's sound ([`StreamOpen::Audio`]), for sessions that may hear it, until the
/// client closes the stream. `hearing` is set for a group session.
async fn serve_audio<R>(r: &mut R, w: &mut transport::SendStream, allowed: bool, hearing: Option<Hearing>) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    use rdesk_proto::AudioHost;
    use tokio::io::AsyncReadExt as _;
    if !allowed {
        let why = t!("this session may not hear the computer", "esta sessão não pode ouvir o computador");
        write_msg(w, &AudioHost::Error(why.into())).await?;
        return Ok(());
    }
    if let Some(why) = crate::audio::why_not() {
        write_msg(w, &AudioHost::Error(why)).await?;
        return Ok(());
    }
    let mut packets = match crate::audio::start() {
        Ok(rx) => rx,
        Err(e) => {
            write_msg(w, &AudioHost::Error(format!("{e:#}"))).await?;
            return Ok(());
        }
    };
    let _ = w.set_priority(15);
    write_msg(w, &AudioHost::Start { sample_rate: crate::audio::RATE, channels: crate::audio::CHANNELS }).await?;
    if let Some((shared, owner, reporter, who)) = &hearing {
        shared.group_sound(*owner, true).await;
        reporter
            .event(tf!("{who} is hearing this computer's sound", "{who} está ouvindo o som deste computador"), false);
    }
    let sent: Result<()> = async {
        let mut buf = [0u8; 64];
        loop {
            tokio::select! {
                p = packets.recv() => match p {
                    Some(p) => write_msg(w, &AudioHost::Packet(crate::audio::newest(p, &mut packets))).await?,
                    None => return Ok(()),
                },
                // The client closed its side: no more sound.
                n = r.read(&mut buf) => if !matches!(n, Ok(n) if n > 0) { return Ok(()) },
            }
        }
    }
    .await;
    if let Some((shared, owner, reporter, who)) = &hearing {
        shared.group_sound(*owner, false).await;
        reporter.event(
            tf!("{who} stopped hearing this computer's sound", "{who} parou de ouvir o som deste computador"),
            false,
        );
    }
    sent
}

/// The black screen at the computer goes away (the session ended).
fn privacy_off() {
    #[cfg(windows)]
    if let Err(e) = crate::win::privacy::set(false) {
        tracing::warn!("black screen: {e:#}");
    }
}

/// What the extensions stream works with.
struct ExtCtx<'a> {
    settings: &'a watch::Sender<VideoSettings>,
    injector: Injector,
    /// What the session may do (with what this computer allows taken out already).
    perms: Perms,
    report: watch::Receiver<(u8, u8, u8)>,
    capturer: Capturer,
    /// The clipboard (when the session may use it), and images copied here waiting for a
    /// client that takes them.
    clipboard: Option<Arc<ClipboardSync>>,
    clip_images: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<Vec<u8>>>>>,
    /// Who is connected (for the restart's reason).
    who: String,
    /// Lock the computer when the session ends ([`ExtClient::LockOnEnd`] sets it).
    lock_on_end: Arc<AtomicBool>,
    /// Where AI agents are turned on or off, when this session may ([`ExtClient::AllowAgents`]).
    switch: Option<Arc<Shared>>,
    /// A keyboard-and-mouse group session ([`Kind::Group`]).
    group: bool,
    /// Whose input this session's is ([`input::NORMAL`] for the normal session).
    owner: input::Owner,
    /// Its account on the server, for the group mail it brings.
    from_user: Option<i64>,
    /// This computer's screens, for a group session.
    screens: watch::Receiver<Vec<ScreenRect>>,
    reporter: crate::control::Reporter,
}

/// The extensions stream ([`StreamOpen::Extensions`]): the picture size limit, the pointer
/// (its position for clients that draw their own, its image for those that show it), the
/// second frame format and automatic quality.
async fn serve_extensions<R>(r: &mut R, w: &mut transport::SendStream, ctx: ExtCtx<'_>) -> Result<()>
where
    R: AsyncRead + Unpin,
{
    use std::sync::atomic::AtomicU8;
    let ExtCtx {
        settings,
        injector,
        perms,
        mut report,
        capturer,
        clipboard,
        clip_images,
        who,
        lock_on_end,
        switch,
        reporter,
        group,
        owner,
        screens,
        from_user,
    } = ctx;
    let (screen, input) = (perms.has(Perm::Screen), perms.has(Perm::Input));
    let (power, privacy) = (perms.has(Perm::Power), perms.has(Perm::Privacy));
    let can_lock = perms.has(Perm::Lock) && screen && crate::lock::supported();
    let (mut privacy_on, mut blocked) = (false, false);
    let ExtClient::Hello { rev } = expect_msg::<_, ExtClient>(r, MAX_SMALL_MSG).await? else {
        return Err(anyhow!("extensions stream must start with Hello"));
    };
    let mut features = Vec::new();
    if screen && rev >= 1 {
        features.extend([Feature::MaxSize, Feature::Cursor]);
    }
    if screen && rev >= 2 {
        features.extend([Feature::Video2, Feature::AutoQuality]);
        if crate::cursor::supported() {
            features.push(Feature::CursorShape);
        }
        if perms.has(Perm::Audio) && crate::audio::supported() {
            features.push(Feature::Audio);
        }
    }
    if rev >= 2 && clipboard.is_some() && ClipboardSync::supports_images() {
        features.push(Feature::ClipboardImage);
    }
    if rev >= 7 && perms.has(Perm::Terminal) {
        features.push(Feature::KeptTerminal);
    }
    if rev >= 2 && perms.has(Perm::Tunnel) {
        features.push(Feature::Tunnel);
    }
    // Restarting, the black screen, blocking the local keyboard: each its own permission.
    if rev >= 2 && power && crate::restart::supported() {
        features.push(Feature::Power);
    }
    #[cfg(windows)]
    if rev >= 2 && privacy && crate::elevation::is_elevated() {
        features.push(Feature::BlockInput);
        if crate::win::privacy::supported() {
            features.push(Feature::Privacy);
        }
    }
    // A phone's system buttons, and typing as text where the host has no keyboard layout.
    if rev >= 3 && input && screen {
        let caps = crate::input::caps();
        if caps.nav {
            features.push(Feature::Nav);
        }
        if caps.text_keys {
            features.push(Feature::TextKeys);
        }
        if caps.multitouch {
            features.push(Feature::MultiTouch);
        }
    }
    // Caps Lock and Num Lock as the client's keyboard has them.
    if rev >= 4 && input && crate::input::locks_supported() {
        features.push(Feature::LockKeys);
    }
    // Locking the computer, now or when the session ends.
    if rev >= 5 && can_lock {
        features.push(Feature::Lock);
    }
    // Moving the pointer by an offset: keyboard and mouse with no picture.
    if rev >= 8 && input {
        features.push(Feature::RelativeMouse);
    }
    // Commands without a terminal, files written at a path (what AI agents use).
    if rev >= 9 && (perms.has(Perm::Terminal) || perms.has(Perm::Upload)) {
        features.push(Feature::Exec);
    }
    // Turning AI agents on or off here, for a person who could do it by hand.
    if rev >= 10 && switch.is_some() {
        features.push(Feature::AllowAgents);
    }
    // A keyboard-and-mouse group: the screens, edge pushes, entering at a point.
    if rev >= 11 && group {
        features.push(Feature::Group);
    }
    // Mail for this computer's app about the group.
    if rev >= 12 && group {
        features.push(Feature::GroupMail);
    }
    // The group's sound: listed even when the computer cannot send it now, so the reason
    // reaches whoever listens.
    if rev >= 13 && group {
        features.push(Feature::GroupSound);
        if perms.has(Perm::Audio) {
            features.push(Feature::Audio);
        }
    }
    write_msg(w, &ExtHost::Hello { rev: rev.min(EXT_REV), features }).await?;
    // What the session may do, in detail, for clients that know it.
    if rev >= 6 {
        write_msg(w, &ExtHost::Perms(perms)).await?;
    }

    // 0: off; 1: on; 2: on, and send the next position even if it did not move.
    let follow = Arc::new(AtomicU8::new(0));
    let shapes_on = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = mpsc::channel::<ExtHost>(4);
    let images_tx = tx.clone();
    let notices = tx.clone();
    let injector_local = injector.clone();
    // A group session: the screens (again when they change), and its own edge pushes.
    let group_task = (group && rev >= 11).then(|| {
        let (tx, injector) = (tx.clone(), injector.clone());
        let (mut screens, mut edges) = (screens, injector.subscribe_edges());
        tokio::spawn(async move {
            let exact = injector.edges_exact().await;
            let rects = screens.borrow_and_update().clone();
            if tx.send(ExtHost::Screens { rects, exact }).await.is_err() {
                return;
            }
            let mut last: [Option<Instant>; 4] = [None; 4];
            let mut watching = true;
            loop {
                tokio::select! {
                    changed = screens.changed(), if watching => {
                        if changed.is_err() {
                            watching = false;
                            continue;
                        }
                        let rects = screens.borrow_and_update().clone();
                        if tx.send(ExtHost::Screens { rects, exact }).await.is_err() {
                            return;
                        }
                    }
                    push = edges.recv() => match push {
                        Ok(p) if p.owner == owner => {
                            let i = match p.side {
                                Side::Left => 0,
                                Side::Right => 1,
                                Side::Top => 2,
                                Side::Bottom => 3,
                            };
                            if last[i].is_some_and(|t| t.elapsed() < EDGE_PUSH_EVERY) {
                                continue;
                            }
                            last[i] = Some(Instant::now());
                            if tx.send(ExtHost::EdgePush { side: p.side, x: p.x, y: p.y }).await.is_err() {
                                return;
                            }
                        }
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                }
            }
        })
    });
    let mut images_task: Option<tokio::task::JoinHandle<()>> = None;
    let poller = {
        let (follow, tx) = (follow.clone(), tx.clone());
        tokio::spawn(async move {
            let mut last = None;
            loop {
                tokio::time::sleep(POINTER_EVERY).await;
                let state = follow.load(Ordering::Acquire);
                if state == 0 {
                    continue;
                }
                let p = injector.pointer().await;
                if state == 2 {
                    follow.store(1, Ordering::Release);
                    last = None;
                }
                if last != Some(p) {
                    last = Some(p);
                    if tx.send(ExtHost::Cursor { x: p.x, y: p.y, visible: p.visible }).await.is_err() {
                        return;
                    }
                }
            }
        })
    };
    // The pointer's image, looked at as often as its position. Each image goes once; after
    // that only its id.
    let shapes = {
        let (on, tx) = (shapes_on.clone(), tx);
        tokio::spawn(async move {
            let mut sent = std::collections::HashSet::new();
            let mut last: Option<u64> = None;
            loop {
                tokio::time::sleep(POINTER_EVERY).await;
                if !on.load(Ordering::Acquire) {
                    last = None;
                    continue;
                }
                let Some((id, image)) = capturer.cursor().await else { continue };
                if last == Some(id) {
                    continue;
                }
                last = Some(id);
                let image = if id == 0 || sent.contains(&id) { None } else { image };
                if image.is_some() {
                    sent.insert(id);
                }
                if tx.send(ExtHost::CursorShape { id, image }).await.is_err() {
                    return;
                }
            }
        })
    };
    let read = async {
        // Images make some messages big.
        while let Some(m) = read_msg::<_, ExtClient>(r, MAX_CONTROL_MSG).await? {
            match m {
                ExtClient::MaxSize { width, height } if screen => {
                    let size = if width == 0 || height == 0 { (0, 0) } else { (width.max(64), height.max(64)) };
                    settings.send_if_modified(|s| std::mem::replace(&mut s.max_size, size) != size);
                }
                ExtClient::Cursor { on } if screen => {
                    follow.store(if on { 2 } else { 0 }, Ordering::Release);
                    // It draws the pointer itself: the capture leaves it out where it can.
                    crate::pointer::set_client_draws(on);
                }
                ExtClient::AutoQuality { on } if screen => {
                    settings.send_if_modified(|s| std::mem::replace(&mut s.auto, on) != on);
                }
                ExtClient::CursorShape { on } if screen => shapes_on.store(on, Ordering::Release),
                ExtClient::ClipboardImages { on } => {
                    if let Some(c) = &clipboard {
                        c.set_images(on);
                        if on
                            && images_task.is_none()
                            && let Some(mut rx) = clip_images.lock().unwrap().take()
                        {
                            let tx = images_tx.clone();
                            images_task = Some(tokio::spawn(async move {
                                while let Some(png) = rx.recv().await {
                                    if tx.send(ExtHost::ClipImage(png)).await.is_err() {
                                        return;
                                    }
                                }
                            }));
                        }
                    }
                }
                ExtClient::ClipImage(png) => {
                    if let Some(c) = &clipboard {
                        c.set_image(png);
                    }
                }
                ExtClient::Power(action) if power => {
                    let safe = action == rdesk_proto::PowerAction::RestartSafeMode;
                    let who = who.clone();
                    let r = tokio::task::spawn_blocking(move || crate::restart::restart(safe, &who)).await?;
                    let text = match r {
                        Ok(()) if safe => t!(
                            "Restarting in safe mode with networking; reconnecting once it is back.",
                            "Reiniciando em modo de segurança com rede; reconectando quando voltar."
                        )
                        .to_string(),
                        Ok(()) => {
                            t!("Restarting; reconnecting once it is back.", "Reiniciando; reconectando quando voltar.")
                                .to_string()
                        }
                        Err(e) => tf!("Could not restart: {e:#}", "Não foi possível reiniciar: {e:#}"),
                    };
                    let _ = notices.send(ExtHost::Notice(text)).await;
                }
                ExtClient::Privacy { on } if privacy => {
                    #[cfg(windows)]
                    let r = tokio::task::spawn_blocking(move || crate::win::privacy::set(on)).await?;
                    #[cfg(not(windows))]
                    let r: Result<()> = Err(anyhow!("only on Windows computers"));
                    match r {
                        Ok(()) => privacy_on = on,
                        Err(e) => {
                            let text = tf!("No black screen: {e:#}", "Sem tela preta: {e:#}");
                            let _ = notices.send(ExtHost::Notice(text)).await;
                        }
                    }
                }
                ExtClient::Nav(action) if input => injector_local.send(InputCmd::Nav(action)),
                ExtClient::Touch(points) if input => injector_local.send(InputCmd::Touch(points)),
                ExtClient::Locks { caps, num } if input => injector_local.send(InputCmd::Locks { caps, num }),
                ExtClient::EnterAt { x, y } if group && input => {
                    reporter.group_pointer(true);
                    injector_local.enter_at(owner, x, y);
                }
                ExtClient::Group(msg) if group => reporter.group_mail(who.clone(), from_user, msg),
                ExtClient::Lock if can_lock => {
                    if let Err(e) = tokio::task::spawn_blocking(crate::lock::lock).await? {
                        let text = tf!("Could not lock it: {e:#}", "Não foi possível bloqueá-lo: {e:#}");
                        let _ = notices.send(ExtHost::Notice(text)).await;
                    }
                }
                ExtClient::LockOnEnd { on } if can_lock => lock_on_end.store(on, Ordering::Release),
                ExtClient::AllowAgents { on } => {
                    let Some(shared) = switch.clone() else {
                        let text = t!(
                            "Only a person with the screen, keyboard and mouse and a terminal here may turn AI agents \
                             on or off.",
                            "Só uma pessoa com a tela, o teclado e o mouse e um terminal aqui pode ligar ou desligar \
                             agentes de IA."
                        );
                        let _ = notices.send(ExtHost::Notice(text.into())).await;
                        continue;
                    };
                    let r =
                        tokio::task::spawn_blocking(move || shared.agents.set_allow(on).map(|a| (shared, a))).await?;
                    match r {
                        Ok((shared, a)) => {
                            let text = if on {
                                tf!("{who} turned AI agents on here", "{who} ligou os agentes de IA aqui")
                            } else {
                                tf!("{who} turned AI agents off here", "{who} desligou os agentes de IA aqui")
                            };
                            tracing::info!("{text}");
                            reporter.event(text, false);
                            let cap = a.ceiling().map(|p| p.intersect(shared.cfg.allow.ceiling()));
                            let _ = notices.send(ExtHost::Agents(cap)).await;
                        }
                        Err(e) => {
                            let text = tf!(
                                "Could not change the AI agents setting: {e:#}",
                                "Não foi possível mudar a configuração de agentes de IA: {e:#}"
                            );
                            let _ = notices.send(ExtHost::Notice(text)).await;
                        }
                    }
                }
                ExtClient::BlockInput { on } if privacy => {
                    let (rtx, rrx) = tokio::sync::oneshot::channel();
                    injector_local.send(InputCmd::BlockLocal(on, rtx));
                    match rrx.await.unwrap_or_else(|_| Err(anyhow!("input thread gone"))) {
                        Ok(()) => blocked = on,
                        Err(e) => {
                            let text = tf!(
                                "Could not block the keyboard and mouse: {e:#}",
                                "Não foi possível bloquear o teclado e o mouse: {e:#}"
                            );
                            let _ = notices.send(ExtHost::Notice(text)).await;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    let write = async {
        loop {
            let m = tokio::select! {
                m = rx.recv() => match m {
                    Some(m) => m,
                    None => break,
                },
                r = report.changed() => {
                    if r.is_err() {
                        break;
                    }
                    let (fps, jpeg_quality, scale_pct) = *report.borrow_and_update();
                    ExtHost::Quality { fps, jpeg_quality, scale_pct }
                }
            };
            write_msg(w, &m).await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let result = tokio::select! {
        r = read => r,
        r = write => r,
    };
    poller.abort();
    shapes.abort();
    if let Some(t) = group_task {
        t.abort();
    }
    if let Some(t) = images_task {
        t.abort();
    }
    // Whoever is at the computer gets it back as soon as the session ends.
    if privacy_on {
        privacy_off();
    }
    if blocked {
        let (rtx, _) = tokio::sync::oneshot::channel();
        injector_local.send(InputCmd::BlockLocal(false, rtx));
    }
    crate::pointer::set_client_draws(false);
    result
}

#[cfg(windows)]
use crate::win::files::{list_as_user, serve_as_user, terminal_as_user, terminal_backend_as_user};

#[cfg(not(windows))]
async fn list_as_user(_: &str) -> Result<(String, Vec<rdesk_proto::DirEntry>), String> {
    Err("not available".into())
}

#[cfg(not(windows))]
async fn serve_as_user<R, W>(_: FileReq, _: &mut R, _: &mut W, _: Option<&std::path::Path>) -> Result<()> {
    Err(anyhow!("not available"))
}

#[cfg(not(windows))]
async fn terminal_as_user<R, W>(_: TermClient, _: &mut R, _: &mut W) -> Result<()> {
    Err(anyhow!("not available"))
}

#[cfg(not(windows))]
async fn terminal_backend_as_user(_: TermClient) -> Result<crate::shells::Backend> {
    Err(anyhow!("not available"))
}

pub fn hex(b: &[u8]) -> String {
    b.iter().take(4).map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::InputRect;

    fn monitor(id: u32, r: InputRect) -> MonitorDesc {
        MonitorDesc {
            info: MonitorInfo {
                id,
                name: format!("m{id}"),
                x: r.x,
                y: r.y,
                width: r.w,
                height: r.h,
                scale: 1.0,
                primary: id == 1,
            },
            input_rect: r,
        }
    }

    #[test]
    fn screen_rects_match_the_injectors_screens() {
        let list = [
            monitor(1, InputRect { x: 0, y: 0, w: 1920, h: 1080 }),
            monitor(2, InputRect { x: -1280, y: 200, w: 1280, h: 1024 }),
        ];
        let rects = screen_rects(&list);
        let given: Vec<_> = screens(&list).into_iter().map(|r| ScreenRect { x: r.x, y: r.y, w: r.w, h: r.h }).collect();
        assert_eq!(rects, given);
        assert_eq!(rects[1], ScreenRect { x: -1280, y: 200, w: 1280, h: 1024 });
    }
}
