//! `rdesk mcp`: an MCP server, on standard input and output, through which an AI agent acts on
//! the computers its agent key reaches.
//!
//! The key (made in the app: Settings → AI agents) says which computers, and each of them
//! says what agents may do there: its owner or managers choose an access profile for agents
//! on the server ("Allow AI agents (MCP)", off by default), and the computer itself must
//! allow agents too (This computer → Security), within a ceiling of its own. Every session
//! and every action is logged on the server and on the computer, as "AI agent <key> of
//! <user>", and the computer shows the session like any other, with Disconnect.
//!
//! The tools offered are only those that some computer of the key allows; each call checks
//! that computer again (the server's listing, then the session's own permissions).
//! The tool list follows the computers: when what they allow changes (agents turned on
//! there, a computer added to the key), the client is told to list the tools again.
//!
//! Nothing here reads the key from the command line: `RDESK_AGENT_KEY`, a file, or the key
//! saved on this computer ([`config::AGENT_KEY_FILE`]), so any MCP client's settings work
//! with no key in them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use rdesk_client::conn::{self, Cmd, ConnectOpts, Extensions, MachineTarget, TicketSource, UiEvent};
use rdesk_client::tunnel::TunnelSpec;
use rdesk_common::account::Api;
use rdesk_common::config::{self, AuthPref, ClientConfig, HostEntry, NetworkConfig, format_host_id, parse_host_id};
use rdesk_common::transport::Connection;
use rdesk_proto::api::{AgentComputer, AgentWho};
use rdesk_proto::{
    DirEntry, Feature, InputEvent, Key, MAX_SMALL_MSG, MouseButton, Perm, Perms, StreamOpen, TermClient, TermHost,
    read_msg, write_msg,
};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};

/// The environment variable that holds the key.
pub const KEY_ENV: &str = "RDESK_AGENT_KEY";
/// The environment variable that names a file holding the key.
pub const KEY_FILE_ENV: &str = "RDESK_AGENT_KEY_FILE";

/// The longest a command may run, and the default.
const MAX_TIMEOUT: u64 = 3600;
const DEFAULT_TIMEOUT: u64 = 120;
/// What is kept of each of a command's outputs (the rest is cut, and it says so).
const MAX_OUTPUT: usize = 512 * 1024;
/// The largest file `read_file` reads (larger: `download_file`).
const MAX_READ: u64 = 16 * 1024 * 1024;
/// The picture is asked for at most this size (coordinates are in its pixels).
const SCREEN_BOX: u32 = 1280;

/// How often the computers are looked at for a change of the tools, between calls.
const WATCH_EVERY: Duration = Duration::from_secs(30);

/// The key: from [`KEY_ENV`], else the file given (or named by [`KEY_FILE_ENV`]), else the
/// one saved on this computer.
pub fn read_key(file: Option<&Path>) -> Result<String> {
    if let Ok(k) = std::env::var(KEY_ENV)
        && !k.trim().is_empty()
    {
        return Ok(k.trim().to_string());
    }
    let saved = config::config_path(config::AGENT_KEY_FILE).ok().filter(|p| p.is_file());
    let file = file.map(Path::to_path_buf).or_else(|| std::env::var_os(KEY_FILE_ENV).map(PathBuf::from)).or(saved);
    if let Some(f) = file {
        let k = std::fs::read_to_string(&f).with_context(|| format!("reading the agent key from {}", f.display()))?;
        let k = k.trim();
        if k.is_empty() {
            bail!("{} is empty", f.display());
        }
        return Ok(k.to_string());
    }
    bail!(
        "no agent key: make one in the app (Settings → AI agents) and save it on this computer, or set {KEY_ENV} \
         (or {KEY_FILE_ENV}, or --key-file)"
    )
}

/// Serve MCP on standard input and output until the client goes away.
pub async fn run(key_file: Option<PathBuf>, server: Option<String>) -> Result<()> {
    let key = read_key(key_file.as_deref())?;
    let (from_key, _) = rdesk_proto::api::parse_agent_key(&key).ok_or_else(|| {
        anyhow!("this is not an rdesk agent key (they start with {})", rdesk_proto::api::AGENT_KEY_PREFIX)
    })?;
    let server = server.unwrap_or(from_key);
    let api = Arc::new(Api::new(&server, Some(key.clone()))?);
    let who = api.agent_who().await.context("the server refused this agent key")?;
    tracing::info!(
        "rdesk mcp: agent key \"{}\" of {} on {} (until {})",
        who.key_name,
        who.user.email,
        who.server_name,
        who.expires_at
    );
    let transport = config::load_toml::<ClientConfig>(config::CLIENT_CONFIG).map(|c| c.transport).unwrap_or_default();
    let mcp = Mcp(Arc::new(State {
        api,
        key,
        who,
        transport,
        listing: tokio::sync::Mutex::new(()),
        remotes: Mutex::new(HashMap::new()),
        shells: Mutex::new(HashMap::new()),
        next_shell: AtomicU32::new(1),
        temp: AtomicU32::new(0),
        offered: Mutex::new(None),
        peer: Mutex::new(None),
    }));
    let service = mcp.clone().serve(rmcp::transport::io::stdio()).await?;
    service.waiting().await?;
    mcp.0.remotes.lock().unwrap().clear();
    Ok(())
}

#[derive(Clone)]
struct Mcp(Arc<State>);

struct State {
    api: Arc<Api>,
    key: String,
    who: AgentWho,
    transport: config::TransportTuning,
    listing: tokio::sync::Mutex<()>,
    remotes: Mutex<HashMap<i64, Arc<Remote>>>,
    shells: Mutex<HashMap<u32, Arc<Shell>>>,
    next_shell: AtomicU32,
    temp: AtomicU32,
    /// What the tools last listed were for (some computer allows it); `None`: not listed
    /// yet, or the client was told to list them again.
    offered: Mutex<Option<Perms>>,
    /// The client, to tell it the tools changed.
    peer: Mutex<Option<rmcp::service::Peer<RoleServer>>>,
}

/// What a session told us so far.
#[derive(Debug, Clone, Default)]
struct Seen {
    connected: bool,
    /// The host's extensions stream answered (with what it offers).
    features: Option<Vec<Feature>>,
    perms: Option<Perms>,
    /// The session ended for good, and why.
    fatal: Option<String>,
    /// Why the last attempt failed, while it retries.
    retrying: Option<String>,
    frames: u64,
}

type Listing = Result<(String, Vec<DirEntry>), String>;

/// One computer's session (kept for the next calls; it ends with the server).
struct Remote {
    handle: conn::Handle,
    seen: watch::Receiver<Seen>,
    listing: Arc<Mutex<Option<tokio::sync::oneshot::Sender<Listing>>>>,
    /// One folder listing at a time (the answer names no request).
    list_lock: tokio::sync::Mutex<()>,
    screen_on: AtomicBool,
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.handle.cmd.send(Cmd::Quit);
    }
}

impl Remote {
    fn conn(&self) -> Result<Connection, String> {
        self.handle.links.borrow().as_ref().map(|(_, c)| c.clone()).ok_or_else(|| "not connected".to_string())
    }

    fn has(&self, f: Feature) -> bool {
        self.seen.borrow().features.as_ref().is_some_and(|l| l.contains(&f))
    }

    fn input(&self, e: InputEvent) {
        let _ = self.handle.cmd.send(Cmd::Input(e));
    }

    /// The size of the picture last seen (what coordinates refer to).
    fn screen_size(&self) -> Option<(u32, u32)> {
        let v = self.handle.view.lock().unwrap();
        (v.monitor != u32::MAX).then_some((v.frame.width, v.frame.height))
    }

    /// Normalized coordinates (0..=65535) of a point of the picture.
    fn point(&self, args: &JsonObject) -> Result<(u16, u16), String> {
        let (w, h) = self.screen_size().ok_or("take a screenshot first: coordinates are in its pixels")?;
        let x = num(args, "x")?.ok_or("x is missing")?;
        let y = num(args, "y")?.ok_or("y is missing")?;
        if x < 0.0 || y < 0.0 || x >= w as f64 || y >= h as f64 {
            return Err(format!("({x}, {y}) is outside the screen, which is {w}×{h}"));
        }
        let n = |v: f64, size: u32| ((v / (size.max(2) - 1) as f64) * 65535.0).round().clamp(0.0, 65535.0) as u16;
        Ok((n(x, w), n(y, h)))
    }
}

/// An open shell.
struct Shell {
    computer: i64,
    name: String,
    tx: mpsc::UnboundedSender<TermClient>,
    out: Arc<Mutex<ShellOut>>,
    wake: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct ShellOut {
    buf: Vec<u8>,
    ended: Option<String>,
}

type Reply = Result<CallToolResult, String>;

fn text(s: impl Into<String>) -> Reply {
    Ok(CallToolResult::success(vec![ContentBlock::text(s.into())]))
}

fn json_reply(v: Value) -> Reply {
    text(serde_json::to_string_pretty(&v).unwrap_or_default())
}

fn str_arg<'a>(args: &'a JsonObject, name: &str) -> Result<Option<&'a str>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{name} must be a string")),
    }
}

fn need_str<'a>(args: &'a JsonObject, name: &str) -> Result<&'a str, String> {
    str_arg(args, name)?.ok_or_else(|| format!("{name} is missing"))
}

fn num(args: &JsonObject, name: &str) -> Result<Option<f64>, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => Ok(n.as_f64()),
        Some(Value::String(s)) => s.trim().parse().map(Some).map_err(|_| format!("{name} must be a number")),
        Some(_) => Err(format!("{name} must be a number")),
    }
}

fn flag(args: &JsonObject, name: &str) -> Result<bool, String> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{name} must be true or false")),
    }
}

/// Whether a ticket request failed for a reason that may pass (the network), not because
/// the server refused.
fn transient(msg: &str) -> bool {
    let m = msg.to_lowercase();
    m.contains("contacting ")
        || m.contains("error sending request")
        || m.contains("timed out")
        || m.contains("connection refused")
}

impl Mcp {
    /// The server's listing of the key's computers, asked again for every call (a revoked
    /// key or a switch turned off counts at once). A key the server no longer accepts ends
    /// every session.
    async fn computers(&self) -> Result<Vec<AgentComputer>, String> {
        // One question at a time.
        let _one = self.0.listing.lock().await;
        match self.0.api.agent_computers().await {
            Ok(list) => {
                self.follow_tools(&list);
                // Sessions of computers the key no longer reaches end.
                let reach: Vec<i64> = list.iter().filter(|c| c.blocked.is_none()).map(|c| c.id).collect();
                self.0.remotes.lock().unwrap().retain(|id, _| reach.contains(id));
                self.0.shells.lock().unwrap().retain(|_, s| reach.contains(&s.computer));
                Ok(list)
            }
            Err(e) => {
                let msg = format!("{e:#}");
                if !transient(&msg) {
                    self.0.remotes.lock().unwrap().clear();
                    self.0.shells.lock().unwrap().clear();
                }
                Err(format!("the rdesk server: {msg}"))
            }
        }
    }

    /// Tell the client to list the tools again when what the computers allow changed since
    /// it last did (once, until it does).
    fn follow_tools(&self, list: &[AgentComputer]) {
        let now = allowed(list);
        let changed = {
            let mut offered = self.0.offered.lock().unwrap();
            match *offered {
                Some(o) if o != now => {
                    *offered = None;
                    true
                }
                _ => false,
            }
        };
        if !changed {
            return;
        }
        let Some(peer) = self.0.peer.lock().unwrap().clone() else { return };
        tracing::info!("the computers allow something else now: the tools changed");
        tokio::spawn(async move {
            if let Err(e) = peer.notify_tool_list_changed().await {
                tracing::debug!("telling the client the tools changed: {e}");
            }
        });
    }

    /// The computer an argument names (its number or name), if the key reaches it now.
    async fn computer(&self, args: &JsonObject) -> Result<AgentComputer, String> {
        let wanted = match args.get("computer") {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => return Err("computer is missing: its name or number, as list_computers gives it".into()),
        };
        let list = self.computers().await?;
        let lower = wanted.to_lowercase();
        let c = list
            .iter()
            .find(|c| c.id.to_string() == wanted)
            .or_else(|| list.iter().find(|c| c.name.to_lowercase() == lower))
            .or_else(|| {
                let mut starts = list.iter().filter(|c| c.name.to_lowercase().starts_with(&lower));
                let first = starts.next();
                if starts.next().is_some() { None } else { first }
            })
            .ok_or_else(|| format!("this agent key does not reach a computer called {wanted}"))?;
        if let Some(why) = &c.blocked {
            return Err(format!("{}: {why}", c.name));
        }
        if !c.online {
            return Err(format!("{} is offline", c.name));
        }
        Ok(c.clone())
    }

    /// The session to computer `c`, started if there is none.
    fn remote(&self, c: &AgentComputer) -> Result<Arc<Remote>, String> {
        if let Some(r) = self.0.remotes.lock().unwrap().get(&c.id)
            && r.seen.borrow().fatal.is_none()
        {
            return Ok(r.clone());
        }
        let id = parse_host_id(&c.endpoint_id).map_err(|e| format!("{}: {e:#}", c.name))?;
        // The ticket is the agent's only credential: no SSH agent, no password asked.
        let entry = HostEntry { id: format_host_id(&id), auth: AuthPref::Password, ..Default::default() };
        let api = self.0.api.clone();
        let machine = c.id;
        let tickets = TicketSource(Arc::new(move |client| {
            let api = api.clone();
            let f: std::pin::Pin<Box<dyn std::future::Future<Output = conn::TicketResult> + Send>> =
                Box::pin(async move {
                    api.agent_ticket(machine, &client).await.map(|(b, r)| (b, r.expires_at)).map_err(|e| {
                        let m = format!("{e:#}");
                        (!transient(&m), m)
                    })
                });
            f
        }));
        let opts = ConnectOpts {
            name: c.name.clone(),
            ask_password_in_ui: true,
            entry,
            id,
            machine: Some(MachineTarget { id: c.id, addrs: c.addrs.clone(), account: None, tickets: Some(tickets) }),
            monitor: None,
            transport: self.0.transport.clone(),
            net: NetworkConfig { relay: Some(self.0.who.relay_url.clone()), token: Some(self.0.key.clone()) },
            clipboard: false,
            // The picture only once a screenshot is asked for.
            video: false,
            extensions: Extensions { max_size: Some((SCREEN_BOX, SCREEN_BOX)), audio: false, ..Default::default() },
            device_key: None,
            audio: None,
            group: false,
        };
        let (tell, seen) = watch::channel(Seen::default());
        let listing: Arc<Mutex<Option<tokio::sync::oneshot::Sender<Listing>>>> = Arc::default();
        let waiting = listing.clone();
        let name = c.name.clone();
        let handle = conn::spawn(opts, move |e| match e {
            UiEvent::Connected(_) => tell.send_modify(|s| {
                s.connected = true;
                s.retrying = None;
            }),
            UiEvent::Perms(p) => tell.send_modify(|s| s.perms = Some(p)),
            UiEvent::Extensions(f) => tell.send_modify(|s| s.features = Some(f)),
            UiEvent::FrameUpdated => tell.send_modify(|s| s.frames += 1),
            UiEvent::Reconnecting { reason, .. } => tell.send_modify(|s| {
                s.connected = false;
                s.retrying = Some(reason);
            }),
            UiEvent::Status(conn::Status::Retrying(reason)) => tell.send_modify(|s| {
                s.connected = false;
                s.retrying = Some(reason);
            }),
            UiEvent::Fatal(why) => {
                tracing::warn!("{name}: {why}");
                tell.send_modify(|s| {
                    s.connected = false;
                    s.fatal = Some(why);
                })
            }
            UiEvent::Quit => tell.send_modify(|s| {
                s.connected = false;
                s.fatal.get_or_insert_with(|| "the session ended".into());
            }),
            // The computer's own password: an agent has none.
            UiEvent::PasswordNeeded { reply, .. } => reply.send(None),
            UiEvent::DirListing { path, result } => {
                if let Some(tx) = waiting.lock().unwrap().take() {
                    let _ = tx.send(result.map(|l| (path, l)));
                }
            }
            UiEvent::Notice(n) => tracing::info!("{name}: {n}"),
            _ => {}
        });
        let r = Arc::new(Remote {
            handle,
            seen,
            listing,
            list_lock: tokio::sync::Mutex::new(()),
            screen_on: AtomicBool::new(false),
        });
        self.0.remotes.lock().unwrap().insert(c.id, r.clone());
        Ok(r)
    }

    /// The session to the computer `args` names, connected, once it may do `need`.
    async fn ready(&self, args: &JsonObject, need: Perm) -> Result<(AgentComputer, Arc<Remote>), String> {
        let c = self.computer(args).await?;
        if !c.perms.has(need) {
            return Err(format!("agents may not {} on {}", need.label().to_lowercase(), c.name));
        }
        let r = self.remote(&c)?;
        // Long enough for the person there to answer when they are asked first.
        let limit = Duration::from_secs(if c.ask { 120 } else { 45 });
        let mut seen = r.seen.clone();
        let waited =
            tokio::time::timeout(limit, seen.wait_for(|s| s.fatal.is_some() || (s.connected && s.features.is_some())))
                .await
                .map(|r| r.is_ok());
        let s = r.seen.borrow().clone();
        if let Some(why) = s.fatal {
            self.0.remotes.lock().unwrap().remove(&c.id);
            return Err(format!("{}: {why}", c.name));
        }
        if waited.is_err() {
            let why = s.retrying.unwrap_or_else(|| {
                if c.ask { "the person at the computer did not answer".into() } else { "it did not answer".into() }
            });
            return Err(format!("could not connect to {} in {} s ({why})", c.name, limit.as_secs()));
        }
        if let Some(p) = s.perms
            && !p.has(need)
        {
            return Err(format!(
                "{} itself does not let agents {} (its setting: This computer → Security)",
                c.name,
                need.label().to_lowercase()
            ));
        }
        Ok((c, r))
    }

    /// One action, for the server's audit log (the computer logs what it sees too).
    fn log(&self, machine: i64, action: String) {
        let api = self.0.api.clone();
        tokio::spawn(async move {
            if let Err(e) = api.agent_log(machine, &action).await {
                tracing::warn!("audit log: {e:#}");
            }
        });
    }

    fn temp_dir(&self) -> PathBuf {
        let n = self.0.temp.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("rdesk-mcp-{}-{n}", std::process::id()))
    }

    // ---- tools ----------------------------------------------------------------------

    async fn list_computers(&self) -> Reply {
        let list = self.computers().await?;
        let out: Vec<Value> = list
            .iter()
            .map(|c| {
                json!({
                    "computer": c.name,
                    "number": c.id,
                    "os": c.os,
                    "online": c.online,
                    "someone_connected": c.in_session,
                    "agents_may": c.perms.iter().map(|p| p.word()).collect::<Vec<_>>(),
                    "asks_the_person_there_first": c.ask,
                    "unavailable": c.blocked,
                })
            })
            .collect();
        json_reply(json!({
            "agent_key": self.0.who.key_name,
            "of": self.0.who.user.email,
            "server": self.0.who.server_name,
            "computers": out,
        }))
    }

    async fn run_command(&self, args: &JsonObject) -> Reply {
        let command = need_str(args, "command")?.to_string();
        let cwd = str_arg(args, "cwd")?.map(str::to_string);
        let secs = num(args, "timeout_secs")?.map_or(DEFAULT_TIMEOUT, |t| t.max(1.0) as u64).min(MAX_TIMEOUT);
        let (c, r) = self.ready(args, Perm::Terminal).await?;
        if !r.has(Feature::Exec) {
            return Err(format!("{} runs an older rdesk without run_command: use shell_open and shell_send", c.name));
        }
        self.log(c.id, format!("ran: {}", one_line(&command)));
        let conn = r.conn()?;
        let started = Instant::now();
        let res = exec(&conn, command, cwd, Duration::from_secs(secs)).await.map_err(|e| format!("{e:#}"))?;
        json_reply(json!({
            "exit_code": res.code,
            "timed_out": res.code.is_none(),
            "seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
            "stdout": cut(&res.out),
            "stderr": cut(&res.err),
        }))
    }

    async fn shell_open(&self, args: &JsonObject) -> Reply {
        let (c, r) = self.ready(args, Perm::Terminal).await?;
        let link = if r.has(Feature::KeptTerminal) {
            rdesk_client::terminal::open_kept(r.handle.links.clone(), 160, 50, false, || {}).await
        } else {
            rdesk_client::terminal::open(r.conn()?, 160, 50, false, || {}).await
        }
        .map_err(|e| format!("{e:#}"))?;
        let out: Arc<Mutex<ShellOut>> = Arc::default();
        let wake = Arc::new(tokio::sync::Notify::new());
        let (o, w, tx) = (out.clone(), wake.clone(), link.tx.clone());
        let mut rx = link.rx;
        tokio::spawn(async move {
            use rdesk_client::terminal::TermEvent;
            while let Some(e) = rx.recv().await {
                {
                    let mut o = o.lock().unwrap();
                    match e {
                        TermEvent::Output(b) => {
                            // What the shell asks a terminal (where the cursor is) is answered.
                            let a = rdesk_client::terminal::answers(&b, (0, 0));
                            if !a.is_empty() {
                                let _ = tx.send(TermClient::Input(a));
                            }
                            o.buf.extend_from_slice(&b);
                            let over = o.buf.len().saturating_sub(MAX_OUTPUT);
                            o.buf.drain(..over);
                        }
                        TermEvent::Exited(code) => o.ended = Some(format!("the shell ended (exit code {code})")),
                        TermEvent::Error(e) => o.ended = Some(e),
                        _ => {}
                    }
                }
                w.notify_one();
            }
            o.lock().unwrap().ended.get_or_insert_with(|| "the shell ended".into());
            w.notify_one();
        });
        let n = self.0.next_shell.fetch_add(1, Ordering::Relaxed);
        let shell = Arc::new(Shell { computer: c.id, name: c.name.clone(), tx: link.tx, out, wake });
        self.0.shells.lock().unwrap().insert(n, shell.clone());
        self.log(c.id, "opened a shell".into());
        let (output, ended) = take_output(&shell, Duration::from_secs(3)).await;
        json_reply(json!({ "shell": n, "computer": c.name, "output": output, "ended": ended }))
    }

    async fn shell(&self, args: &JsonObject) -> Result<Arc<Shell>, String> {
        let n = num(args, "shell")?.ok_or("shell is missing: the number shell_open gave")? as u32;
        let s = self.0.shells.lock().unwrap().get(&n).cloned().ok_or_else(|| format!("there is no shell {n}"))?;
        // Still allowed there?
        let c = self.computer(&JsonObject::from_iter([("computer".to_string(), json!(s.computer))])).await?;
        if !c.perms.has(Perm::Terminal) {
            self.0.shells.lock().unwrap().remove(&n);
            return Err(format!("agents may no longer use a terminal on {}", s.name));
        }
        Ok(s)
    }

    async fn shell_send(&self, args: &JsonObject) -> Reply {
        let s = self.shell(args).await?;
        let mut input = need_str(args, "text")?.to_string();
        if !matches!(args.get("enter"), Some(Value::Bool(false))) {
            input.push('\r');
        }
        let wait = num(args, "wait_secs")?.unwrap_or(2.0).clamp(0.0, 60.0);
        self.log(s.computer, format!("typed in a shell: {}", one_line(&input)));
        s.tx.send(TermClient::Input(input.into_bytes())).map_err(|_| "the shell is closed")?;
        let (output, ended) = take_output(&s, Duration::from_secs_f64(wait)).await;
        json_reply(json!({ "output": output, "ended": ended }))
    }

    async fn shell_read(&self, args: &JsonObject) -> Reply {
        let s = self.shell(args).await?;
        let wait = num(args, "wait_secs")?.unwrap_or(1.0).clamp(0.0, 60.0);
        let (output, ended) = take_output(&s, Duration::from_secs_f64(wait)).await;
        json_reply(json!({ "output": output, "ended": ended }))
    }

    async fn shell_close(&self, args: &JsonObject) -> Reply {
        let n = num(args, "shell")?.ok_or("shell is missing")? as u32;
        let s = self.0.shells.lock().unwrap().remove(&n).ok_or_else(|| format!("there is no shell {n}"))?;
        let _ = s.tx.send(TermClient::Close);
        self.log(s.computer, "closed a shell".into());
        text(format!("shell {n} closed"))
    }

    async fn list_dir(&self, r: &Remote, path: &str) -> Listing {
        let _one = r.list_lock.lock().await;
        let (tx, rx) = tokio::sync::oneshot::channel();
        *r.listing.lock().unwrap() = Some(tx);
        let _ = r.handle.cmd.send(Cmd::ListDir(path.to_string()));
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(l)) => l,
            _ => Err("the computer did not answer".into()),
        }
    }

    async fn list_files(&self, args: &JsonObject) -> Reply {
        let path = str_arg(args, "path")?.unwrap_or("~").to_string();
        let (c, r) = self.ready(args, Perm::Download).await?;
        self.log(c.id, format!("listed {path}"));
        let (path, list) = self.list_dir(&r, &path).await?;
        let entries: Vec<Value> = list
            .iter()
            .map(|e| {
                if e.is_dir {
                    json!({ "name": e.name, "folder": true })
                } else {
                    json!({ "name": e.name, "bytes": e.size })
                }
            })
            .collect();
        json_reply(json!({ "path": path, "entries": entries }))
    }

    /// The size of a file, from its folder's listing (None: unknown).
    async fn file_size(&self, r: &Remote, path: &str) -> Option<u64> {
        let cut = path.rfind(['/', '\\'])?;
        let (dir, name) = (&path[..cut.max(1)], &path[cut + 1..]);
        let (_, list) = self.list_dir(r, dir).await.ok()?;
        list.iter().find(|e| e.name == name && !e.is_dir).map(|e| e.size)
    }

    async fn read_file(&self, args: &JsonObject) -> Reply {
        let path = need_str(args, "path")?.to_string();
        let max = num(args, "max_bytes")?.map_or(256 * 1024, |m| m.max(1.0) as usize);
        let (c, r) = self.ready(args, Perm::Download).await?;
        if let Some(size) = self.file_size(&r, &path).await
            && size > MAX_READ
        {
            return Err(format!("{path} has {size} bytes: use download_file for files over {MAX_READ}"));
        }
        self.log(c.id, format!("read {path}"));
        let dir = self.temp_dir();
        let got = rdesk_common::files::pull(&r.conn()?, &path, &dir, &mut |_, _| {}).await;
        let res = got.and_then(|p| Ok(std::fs::read(p)?));
        let _ = std::fs::remove_dir_all(&dir);
        let bytes = res.map_err(|e| format!("{e:#}"))?;
        let total = bytes.len();
        let shown = &bytes[..total.min(max)];
        let mut body = match std::str::from_utf8(shown) {
            Ok(s) => s.to_string(),
            Err(e) if e.valid_up_to() + 4 > shown.len() => String::from_utf8_lossy(&shown[..e.valid_up_to()]).into(),
            Err(_) => return Err(format!("{path} is not text ({total} bytes): use download_file")),
        };
        if total > max {
            body.push_str(&format!("\n[… {} more bytes not shown]", total - max));
        }
        text(body)
    }

    async fn download_file(&self, args: &JsonObject) -> Reply {
        let path = need_str(args, "path")?.to_string();
        let to = PathBuf::from(need_str(args, "to")?);
        let (c, r) = self.ready(args, Perm::Download).await?;
        self.log(c.id, format!("copied {path} from it"));
        let saved =
            rdesk_common::files::pull(&r.conn()?, &path, &to, &mut |_, _| {}).await.map_err(|e| format!("{e:#}"))?;
        text(format!("saved as {}", saved.display()))
    }

    async fn push(&self, c: &AgentComputer, r: &Remote, local: &Path, remote: &str, overwrite: bool) -> Reply {
        if !r.has(Feature::Exec) {
            return Err(format!("{} runs an older rdesk that cannot save files to a chosen place", c.name));
        }
        let saved =
            rdesk_common::files::push_to(&r.conn()?, local, remote, overwrite).await.map_err(|e| format!("{e:#}"))?;
        text(format!("saved as {saved}"))
    }

    async fn write_file(&self, args: &JsonObject) -> Reply {
        let path = need_str(args, "path")?.to_string();
        let content = need_str(args, "content")?.to_string();
        let overwrite = flag(args, "overwrite")?;
        let (c, r) = self.ready(args, Perm::Upload).await?;
        self.log(c.id, format!("wrote {path} ({} bytes)", content.len()));
        let dir = self.temp_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let local = dir.join("content");
        std::fs::write(&local, content).map_err(|e| e.to_string())?;
        let res = self.push(&c, &r, &local, &path, overwrite).await;
        let _ = std::fs::remove_dir_all(&dir);
        res
    }

    async fn upload_file(&self, args: &JsonObject) -> Reply {
        let from = PathBuf::from(need_str(args, "from")?);
        let path = need_str(args, "path")?.to_string();
        let overwrite = flag(args, "overwrite")?;
        if !from.is_file() {
            return Err(format!("{} is not a file here", from.display()));
        }
        let (c, r) = self.ready(args, Perm::Upload).await?;
        self.log(c.id, format!("copied {} to {path}", from.display()));
        self.push(&c, &r, &from, &path, overwrite).await
    }

    async fn screenshot(&self, args: &JsonObject) -> Reply {
        let (c, r) = self.ready(args, Perm::Screen).await?;
        let mut seen = r.seen.clone();
        if !r.screen_on.swap(true, Ordering::SeqCst) {
            let _ = r.handle.cmd.send(Cmd::ShowScreen);
        }
        let first = tokio::time::timeout(Duration::from_secs(20), seen.wait_for(|s| s.frames > 0 || s.fatal.is_some()))
            .await
            .map(|_| ());
        if first.is_err() {
            return Err(format!("{} sent no picture", c.name));
        }
        // Until the picture settles (tiles come in pieces), up to a few seconds.
        let start = Instant::now();
        loop {
            let _ = conn::take_frame(&r.handle.view);
            let before = seen.borrow().frames;
            let more = tokio::time::timeout(Duration::from_millis(400), seen.wait_for(|s| s.frames > before))
                .await
                .map(|_| ());
            if more.is_err() || start.elapsed() > Duration::from_secs(4) {
                break;
            }
        }
        let (w, h, rgba) = {
            let v = r.handle.view.lock().unwrap();
            if v.monitor == u32::MAX {
                return Err(format!("{} sent no picture", c.name));
            }
            (v.frame.width, v.frame.height, v.frame.data.clone())
        };
        self.log(c.id, "took a screenshot".into());
        let jpeg = tokio::task::spawn_blocking(move || jpeg(w, h, &rgba)).await.map_err(|e| e.to_string())??;
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(jpeg);
        Ok(CallToolResult::success(vec![
            ContentBlock::image(b64, "image/jpeg"),
            ContentBlock::text(format!(
                "{}'s screen, {w}×{h} pixels: click, move_mouse and scroll take x and y in these pixels",
                c.name
            )),
        ]))
    }

    async fn click(&self, args: &JsonObject) -> Reply {
        let button = match str_arg(args, "button")?.unwrap_or("left") {
            "left" => MouseButton::Left,
            "right" => MouseButton::Right,
            "middle" => MouseButton::Middle,
            b => return Err(format!("unknown button {b}: left, right or middle")),
        };
        let times = if flag(args, "double")? { 2 } else { 1 };
        let (c, r) = self.ready(args, Perm::Input).await?;
        let (x, y) = r.point(args)?;
        self.log(c.id, format!("clicked at {}, {}", num(args, "x")?.unwrap_or(0.0), num(args, "y")?.unwrap_or(0.0)));
        r.input(InputEvent::MouseMove { x, y });
        for _ in 0..times {
            r.input(InputEvent::MouseButton { button, down: true });
            r.input(InputEvent::MouseButton { button, down: false });
        }
        text("done")
    }

    async fn move_mouse(&self, args: &JsonObject) -> Reply {
        let (c, r) = self.ready(args, Perm::Input).await?;
        let (x, y) = r.point(args)?;
        self.log(c.id, "moved the mouse".into());
        r.input(InputEvent::MouseMove { x, y });
        text("done")
    }

    async fn scroll(&self, args: &JsonObject) -> Reply {
        let dy = num(args, "down")?.unwrap_or(0.0);
        let dx = num(args, "right")?.unwrap_or(0.0);
        let (c, r) = self.ready(args, Perm::Input).await?;
        if args.contains_key("x") || args.contains_key("y") {
            let (x, y) = r.point(args)?;
            r.input(InputEvent::MouseMove { x, y });
        }
        self.log(c.id, "scrolled".into());
        // Positive is up and right on the wire.
        r.input(InputEvent::Scroll { dx: dx as f32, dy: -dy as f32 });
        text("done")
    }

    async fn type_text(&self, args: &JsonObject) -> Reply {
        let t = need_str(args, "text")?.to_string();
        let (c, r) = self.ready(args, Perm::Input).await?;
        self.log(c.id, format!("typed {} characters", t.chars().count()));
        r.input(InputEvent::Text { text: t });
        text("done")
    }

    async fn press_keys(&self, args: &JsonObject) -> Reply {
        let keys = need_str(args, "keys")?.to_string();
        let combos = keys.split_whitespace().map(parse_combo).collect::<Result<Vec<_>, _>>()?;
        if combos.is_empty() {
            return Err("keys is empty".into());
        }
        let (c, r) = self.ready(args, Perm::Input).await?;
        self.log(c.id, format!("pressed {keys}"));
        for combo in combos {
            for &k in &combo {
                r.input(InputEvent::Key { key: k, down: true });
            }
            for &k in combo.iter().rev() {
                r.input(InputEvent::Key { key: k, down: false });
            }
        }
        text("done")
    }

    async fn open_tunnel(&self, args: &JsonObject) -> Reply {
        let port = num(args, "port")?.ok_or("port is missing")?;
        if !(1.0..=65535.0).contains(&port) {
            return Err("port must be between 1 and 65535".into());
        }
        let host = str_arg(args, "host")?.unwrap_or("localhost").to_string();
        let (c, r) = self.ready(args, Perm::Tunnel).await?;
        let local = match num(args, "local_port")? {
            Some(p) if (1.0..=65535.0).contains(&p) => p as u16,
            Some(_) => return Err("local_port must be between 1 and 65535".into()),
            None => std::net::TcpListener::bind("127.0.0.1:0")
                .and_then(|l| l.local_addr())
                .map(|a| a.port())
                .map_err(|e| e.to_string())?,
        };
        let port = port as u16;
        self.log(c.id, format!("opened a tunnel to {host}:{port}"));
        let _ = r.handle.cmd.send(Cmd::Tunnel(TunnelSpec { local, host: host.clone(), port }));
        text(format!(
            "localhost:{local} on this computer now leads to {host}:{port} as {} reaches it (while this MCP server runs)",
            c.name
        ))
    }

    async fn call(&self, name: &str, args: &JsonObject) -> Option<Reply> {
        Some(match name {
            "list_computers" => self.list_computers().await,
            "run_command" => self.run_command(args).await,
            "shell_open" => self.shell_open(args).await,
            "shell_send" => self.shell_send(args).await,
            "shell_read" => self.shell_read(args).await,
            "shell_close" => self.shell_close(args).await,
            "list_files" => self.list_files(args).await,
            "read_file" => self.read_file(args).await,
            "download_file" => self.download_file(args).await,
            "write_file" => self.write_file(args).await,
            "upload_file" => self.upload_file(args).await,
            "screenshot" => self.screenshot(args).await,
            "click" => self.click(args).await,
            "move_mouse" => self.move_mouse(args).await,
            "scroll" => self.scroll(args).await,
            "type_text" => self.type_text(args).await,
            "press_keys" => self.press_keys(args).await,
            "open_tunnel" => self.open_tunnel(args).await,
            _ => return None,
        })
    }
}

impl ServerHandler for Mcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_tool_list_changed().build())
            .with_server_info(Implementation::new("rdesk", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "rdesk reaches the computers this agent key was given. Start with list_computers: it says \
                 what agents may do on each. People see an agent's session on the computer and can end it; \
                 some computers ask the person there first. Everything is logged.",
            )
    }

    async fn on_initialized(&self, ctx: rmcp::service::NotificationContext<RoleServer>) {
        *self.0.peer.lock().unwrap() = Some(ctx.peer);
        // Between calls too: a computer turned on for agents shows its tools without one.
        let me = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(WATCH_EVERY).await;
                if me.0.peer.lock().unwrap().as_ref().is_none_or(|p| p.is_transport_closed()) {
                    return;
                }
                if me.0.offered.lock().unwrap().is_some() {
                    let _ = me.computers().await;
                }
            }
        });
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        // What some computer allows (all of them, offline or not, while the key reaches them).
        let perms = self.computers().await.map_or(Perms::NONE, |l| allowed(&l));
        *self.0.offered.lock().unwrap() = Some(perms);
        Ok(ListToolsResult::with_all_items(tools(perms)))
    }

    async fn call_tool(
        &self,
        req: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let args = req.arguments.unwrap_or_default();
        match self.call(&req.name, &args).await {
            None => Err(McpError::invalid_params(format!("no tool called {}", req.name), None)),
            Some(Ok(r)) => Ok(r.into()),
            Some(Err(e)) => Ok(CallToolResult::error(vec![ContentBlock::text(e)]).into()),
        }
    }
}

// ---- commands ---------------------------------------------------------------------------

struct Ran {
    out: Vec<u8>,
    err: Vec<u8>,
    /// None: it ran out of time (and was stopped).
    code: Option<u32>,
}

/// Run `command` on the host ([`TermClient::Exec`]), stopping it after `limit`.
async fn exec(conn: &Connection, command: String, cwd: Option<String>, limit: Duration) -> Result<Ran> {
    let (mut w, mut r) = conn.open_bi().await?;
    write_msg(&mut w, &StreamOpen::Terminal).await?;
    write_msg(&mut w, &TermClient::Exec { command, cwd }).await?;
    let mut ran = Ran { out: Vec::new(), err: Vec::new(), code: None };
    let keep = |buf: &mut Vec<u8>, b: Vec<u8>| {
        let room = (MAX_OUTPUT + 1).saturating_sub(buf.len());
        buf.extend_from_slice(&b[..b.len().min(room)]);
    };
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let m = match tokio::time::timeout_at(deadline, read_msg::<_, TermHost>(&mut r, MAX_SMALL_MSG)).await {
            // Out of time: closing our side stops it there.
            Err(_) => break,
            Ok(m) => m?,
        };
        match m {
            Some(TermHost::Output(b)) => keep(&mut ran.out, b),
            Some(TermHost::ErrOutput(b)) => keep(&mut ran.err, b),
            Some(TermHost::Exited(c)) => {
                ran.code = Some(c);
                break;
            }
            Some(TermHost::Error(e)) => bail!("{e}"),
            Some(_) => {}
            None => bail!("the computer closed the command's stream"),
        }
    }
    let _ = w.finish();
    Ok(ran)
}

/// Output as text, cut at [`MAX_OUTPUT`] (saying so).
fn cut(b: &[u8]) -> String {
    let mut s = String::from_utf8_lossy(&b[..b.len().min(MAX_OUTPUT)]).into_owned();
    if b.len() > MAX_OUTPUT {
        s.push_str("\n[… cut: the output was longer]");
    }
    s
}

fn one_line(s: &str) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let flat = flat.trim();
    if flat.chars().count() > 200 { format!("{}…", flat.chars().take(200).collect::<String>()) } else { flat.into() }
}

/// What a shell printed since the last look: waits up to `wait` for it to go quiet.
async fn take_output(s: &Shell, wait: Duration) -> (String, Option<String>) {
    let deadline = Instant::now() + wait;
    loop {
        let (have, ended) = {
            let o = s.out.lock().unwrap();
            (!o.buf.is_empty(), o.ended.is_some())
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if ended || left.is_zero() {
            break;
        }
        // Quiet for a moment after something came: that is the answer.
        let quiet = if have { Duration::from_millis(300).min(left) } else { left };
        if tokio::time::timeout(quiet, s.wake.notified()).await.is_err() && have {
            break;
        }
    }
    let mut o = s.out.lock().unwrap();
    let bytes = std::mem::take(&mut o.buf);
    (plain(&bytes), o.ended.clone())
}

/// Terminal output as plain text: no escape sequences, no carriage returns before newlines.
fn plain(b: &[u8]) -> String {
    let s = String::from_utf8_lossy(b);
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '\x1b' => match it.next() {
                // CSI: parameters, then one final character.
                Some('[') => {
                    for c in it.by_ref() {
                        if ('\x40'..='\x7e').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC (window titles): up to BEL or ESC \.
                Some(']') => {
                    while let Some(c) = it.next() {
                        if c == '\x07' {
                            break;
                        }
                        if c == '\x1b' {
                            it.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if it.peek() == Some(&'\n') => {}
            '\r' => out.push('\n'),
            c if c.is_control() && c != '\n' && c != '\t' => {}
            c => out.push(c),
        }
    }
    out
}

/// `ctrl+shift+t`, `Enter`, `alt+F4`, `a`: the keys pressed together, modifiers first.
fn parse_combo(s: &str) -> Result<Vec<Key>, String> {
    let parts: Vec<&str> = s.split('+').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return Err(format!("no key in {s}"));
    }
    parts.iter().map(|p| key_named(p).ok_or_else(|| format!("unknown key {p} (in {s})"))).collect()
}

fn key_named(name: &str) -> Option<Key> {
    let lower = name.to_lowercase();
    let k = match lower.as_str() {
        "ctrl" | "control" => Key::ControlLeft,
        "shift" => Key::ShiftLeft,
        "alt" | "option" => Key::AltLeft,
        "altgr" => Key::AltRight,
        "win" | "windows" | "meta" | "super" | "cmd" | "command" => Key::MetaLeft,
        "enter" | "return" => Key::Enter,
        "esc" | "escape" => Key::Escape,
        "tab" => Key::Tab,
        "space" => Key::Space,
        "backspace" => Key::Backspace,
        "del" | "delete" => Key::Delete,
        "ins" | "insert" => Key::Insert,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" | "pgup" => Key::PageUp,
        "pagedown" | "pgdn" => Key::PageDown,
        "up" => Key::ArrowUp,
        "down" => Key::ArrowDown,
        "left" => Key::ArrowLeft,
        "right" => Key::ArrowRight,
        "-" => Key::Minus,
        "=" => Key::Equal,
        "," => Key::Comma,
        "." => Key::Period,
        "/" => Key::Slash,
        ";" => Key::Semicolon,
        "'" => Key::Quote,
        "[" => Key::BracketLeft,
        "]" => Key::BracketRight,
        "\\" => Key::Backslash,
        "`" => Key::Backquote,
        _ => {
            let mut chars = lower.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if c.is_ascii_lowercase() {
                    return Key::ALL.iter().copied().find(|k| k.name() == format!("Key{}", c.to_ascii_uppercase()));
                }
                if c.is_ascii_digit() {
                    return Key::ALL.iter().copied().find(|k| k.name() == format!("Digit{c}"));
                }
            }
            return Key::ALL.iter().copied().find(|k| k.name().eq_ignore_ascii_case(name));
        }
    };
    Some(k)
}

fn jpeg(w: u32, h: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| e.to_string())?;
    Ok(out)
}

// ---- the tools' descriptions -------------------------------------------------------------

fn schema(props: Value, required: &[&str]) -> Arc<JsonObject> {
    let mut props = props.as_object().cloned().unwrap_or_default();
    let mut req: Vec<&str> = required.to_vec();
    if !props.contains_key("shell") {
        props.insert(
            "computer".into(),
            json!({ "type": "string", "description": "The computer's name or number, as list_computers gives it" }),
        );
        req.insert(0, "computer");
    }
    let s = json!({ "type": "object", "properties": props, "required": req });
    Arc::new(s.as_object().cloned().unwrap_or_default())
}

fn tool(name: &'static str, desc: &'static str, schema: Arc<JsonObject>, read_only: bool) -> Tool {
    Tool::new(name, desc, schema).annotate(ToolAnnotations::new().read_only(read_only).destructive(!read_only))
}

/// The tools some computer of the key allows (`perms`: what they allow together).
/// What some computer of the key allows agents.
fn allowed(list: &[AgentComputer]) -> Perms {
    list.iter().fold(Perms::NONE, |a, c| a.union(c.perms))
}

fn tools(perms: Perms) -> Vec<Tool> {
    let mut out = vec![tool(
        "list_computers",
        "The computers this agent key reaches: online or not, their system, what agents may do on each, \
         and whether the person there is asked first.",
        Arc::new(json!({ "type": "object", "properties": {} }).as_object().cloned().unwrap_or_default()),
        true,
    )];
    if perms.has(Perm::Terminal) {
        out.push(tool(
            "run_command",
            "Run a command on a computer and return its output, errors and exit code. Windows runs it in \
             PowerShell, other systems in bash (sh). It runs as the person signed in there, without a \
             terminal (nothing can be typed into it), and is stopped after timeout_secs.",
            schema(
                json!({
                    "command": { "type": "string", "description": "The command line" },
                    "cwd": { "type": "string", "description": "The folder to run it in (default: home)" },
                    "timeout_secs": { "type": "number", "description": "Stop it after this many seconds (default 120, at most 3600)" },
                }),
                &["command"],
            ),
            false,
        ));
        out.push(tool(
            "shell_open",
            "Open an interactive shell on a computer (it survives a dropped connection). Returns its number \
             and what it printed first.",
            schema(json!({}), &[]),
            false,
        ));
        out.push(tool(
            "shell_send",
            "Type into a shell (Enter is added unless enter is false), then return what it printed until it \
             went quiet or wait_secs passed.",
            schema(
                json!({
                    "shell": { "type": "number", "description": "The number shell_open gave" },
                    "text": { "type": "string", "description": "What to type" },
                    "enter": { "type": "boolean", "description": "Press Enter after it (default true)" },
                    "wait_secs": { "type": "number", "description": "Wait at most this long for output (default 2)" },
                }),
                &["shell", "text"],
            ),
            false,
        ));
        out.push(tool(
            "shell_read",
            "What a shell printed since the last look (waits up to wait_secs for something).",
            schema(
                json!({
                    "shell": { "type": "number", "description": "The number shell_open gave" },
                    "wait_secs": { "type": "number", "description": "Wait at most this long (default 1)" },
                }),
                &["shell"],
            ),
            true,
        ));
        out.push(tool(
            "shell_close",
            "Close a shell (what runs in it ends).",
            schema(json!({ "shell": { "type": "number", "description": "The number shell_open gave" } }), &["shell"]),
            false,
        ));
    }
    if perms.has(Perm::Download) {
        out.push(tool(
            "list_files",
            "List a folder on a computer (~ is the home folder).",
            schema(json!({ "path": { "type": "string", "description": "The folder (default ~)" } }), &[]),
            true,
        ));
        out.push(tool(
            "read_file",
            "Read a text file on a computer.",
            schema(
                json!({
                    "path": { "type": "string", "description": "The file's path there" },
                    "max_bytes": { "type": "number", "description": "Show at most this much (default 262144)" },
                }),
                &["path"],
            ),
            true,
        ));
        out.push(tool(
            "download_file",
            "Copy a file from a computer to a folder on this computer (where this MCP server runs).",
            schema(
                json!({
                    "path": { "type": "string", "description": "The file's path there" },
                    "to": { "type": "string", "description": "The folder here to save it in" },
                }),
                &["path", "to"],
            ),
            false,
        ));
    }
    if perms.has(Perm::Upload) {
        out.push(tool(
            "write_file",
            "Write text to a file on a computer. Its folder must exist; an existing file is replaced only \
             with overwrite.",
            schema(
                json!({
                    "path": { "type": "string", "description": "The file's path there" },
                    "content": { "type": "string", "description": "What it holds" },
                    "overwrite": { "type": "boolean", "description": "Replace an existing file (default false)" },
                }),
                &["path", "content"],
            ),
            false,
        ));
        out.push(tool(
            "upload_file",
            "Copy a file from this computer (where this MCP server runs) to a path on a computer.",
            schema(
                json!({
                    "from": { "type": "string", "description": "The file here" },
                    "path": { "type": "string", "description": "Its path there (the folder must exist)" },
                    "overwrite": { "type": "boolean", "description": "Replace an existing file (default false)" },
                }),
                &["from", "path"],
            ),
            false,
        ));
    }
    if perms.has(Perm::Screen) {
        out.push(tool(
            "screenshot",
            "A picture of a computer's screen (at most 1280 pixels wide or tall). Mouse tools take x and y \
             in its pixels.",
            schema(json!({}), &[]),
            true,
        ));
    }
    if perms.has(Perm::Input) {
        let point = |extra: Value| {
            let mut p = json!({
                "x": { "type": "number", "description": "Pixels from the left of the last screenshot" },
                "y": { "type": "number", "description": "Pixels from the top of the last screenshot" },
            });
            if let (Some(p), Some(e)) = (p.as_object_mut(), extra.as_object()) {
                p.extend(e.clone());
            }
            p
        };
        out.push(tool(
            "click",
            "Click on a computer's screen, at a point of the last screenshot.",
            schema(
                point(json!({
                    "button": { "type": "string", "enum": ["left", "right", "middle"], "description": "Default left" },
                    "double": { "type": "boolean", "description": "Double-click" },
                })),
                &["x", "y"],
            ),
            false,
        ));
        out.push(tool(
            "move_mouse",
            "Move the pointer to a point of the last screenshot.",
            schema(point(json!({})), &["x", "y"]),
            false,
        ));
        out.push(tool(
            "scroll",
            "Scroll (at a point of the last screenshot, if given): down and right in notches, negative for \
             up and left.",
            schema(
                point(json!({
                    "down": { "type": "number", "description": "Notches down (negative: up)" },
                    "right": { "type": "number", "description": "Notches right (negative: left)" },
                })),
                &[],
            ),
            false,
        ));
        out.push(tool(
            "type_text",
            "Type text on a computer, into whatever has the focus there.",
            schema(json!({ "text": { "type": "string", "description": "What to type" } }), &["text"]),
            false,
        ));
        out.push(tool(
            "press_keys",
            "Press keys on a computer: combinations separated by spaces, keys in one joined by +, for example \
             \"ctrl+c\", \"alt+F4\", \"Enter\", \"ctrl+shift+Escape\", \"down down Enter\".",
            schema(json!({ "keys": { "type": "string", "description": "The keys" } }), &["keys"]),
            false,
        ));
    }
    if perms.has(Perm::Tunnel) {
        out.push(tool(
            "open_tunnel",
            "Make a port on this computer (where this MCP server runs) lead to a port the computer reaches \
             (localhost: the computer itself), for as long as this MCP server runs.",
            schema(
                json!({
                    "port": { "type": "number", "description": "The port there" },
                    "host": { "type": "string", "description": "As the computer reaches it (default localhost)" },
                    "local_port": { "type": "number", "description": "The port here (default: a free one)" },
                }),
                &["port"],
            ),
            false,
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_by_name() {
        assert_eq!(parse_combo("ctrl+shift+t").unwrap(), vec![Key::ControlLeft, Key::ShiftLeft, Key::KeyT]);
        assert_eq!(parse_combo("Enter").unwrap(), vec![Key::Enter]);
        assert_eq!(parse_combo("alt+F4").unwrap(), vec![Key::AltLeft, Key::F4]);
        assert_eq!(parse_combo("7").unwrap(), vec![Key::Digit7]);
        assert_eq!(parse_combo("PageDown").unwrap(), vec![Key::PageDown]);
        assert!(parse_combo("ctrl+nope").is_err());
    }

    #[test]
    fn terminal_output_as_text() {
        assert_eq!(plain(b"\x1b[32mok\x1b[0m\r\n\x1b]0;title\x07PS C:\\> "), "ok\nPS C:\\> ");
    }

    #[test]
    fn tools_follow_what_is_allowed() {
        let names = |p: Perms| tools(p).into_iter().map(|t| t.name.to_string()).collect::<Vec<_>>();
        assert_eq!(names(Perms::NONE), ["list_computers"]);
        let t = names(Perms::of(&[Perm::Terminal]));
        assert!(t.contains(&"run_command".to_string()) && !t.contains(&"screenshot".to_string()));
        let all = names(Perms::AGENT_MAX);
        assert!(all.contains(&"open_tunnel".to_string()) && all.contains(&"click".to_string()));
    }

    #[test]
    fn the_key_never_comes_from_arguments() {
        // Only the environment or a file: `rdesk mcp` has no argument for it.
        let dir = std::env::temp_dir().join(format!("rdesk-mcp-key-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("key");
        std::fs::write(&f, "  rdagent_x.y\n").unwrap();
        if std::env::var(KEY_ENV).is_err() {
            assert_eq!(read_key(Some(&f)).unwrap(), "rdagent_x.y");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
