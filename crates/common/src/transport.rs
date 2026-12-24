//! Networking on iroh: QUIC with hole punching and an optional private relay, the host
//! identity, and link tuning.
//!
//! A host is addressed by its **ID**, the Ed25519 public key of its endpoint. iroh's TLS
//! authenticates every connection against that key, so there is nothing to pin or to
//! trust on first use: dialing an ID only ever reaches the machine holding its secret key.
//!
//! How a client finds the host:
//! * **Relay** (the rdesk server's, when signed in): both sides keep a connection to it; the first
//!   packets go through it and iroh switches to a direct path once hole punching succeeds.
//! * **Address** (the host entry's `addr`): tried directly — LAN, port forwarding, IPv6.
//!
//! Nothing is published anywhere else: no public DNS, no third-party relays.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
pub use iroh::Endpoint;
pub use iroh::SecretKey;
use iroh::endpoint::{BindOpts, IdleTimeout, MtuDiscoveryConfig, QuicTransportConfig, presets};
pub use iroh::endpoint::{Connection, ConnectionError, Incoming, IncomingAddr, RecvStream, SendStream, VarInt};
use iroh::{EndpointAddr, EndpointId, RelayMap, RelayMode, RelayUrl, Watcher as _};

use crate::config::{self, Congestion, NetworkConfig, TransportTuning};
use crate::uplink::Uplink;

/// Label for the TLS exporter that binds authentication to this QUIC connection.
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-rdesk-auth-v1";

/// Start of the error when the computer that answered holds another ID (callers treat it
/// as final: retrying cannot help).
pub const WRONG_HOST_ID: &str = "wrong host ID";

/// Application close codes.
pub mod close {
    use iroh::endpoint::VarInt;
    pub const NORMAL: VarInt = VarInt::from_u32(0);
    pub const AUTH_FAILED: VarInt = VarInt::from_u32(1);
    pub const REPLACED: VarInt = VarInt::from_u32(2);
    pub const PROTOCOL: VarInt = VarInt::from_u32(3);
    pub const SHUTDOWN: VarInt = VarInt::from_u32(5);
    /// Someone at the host ended the session; don't reconnect.
    pub const KICKED: VarInt = VarInt::from_u32(6);
    /// The person at the host said no (consent); don't reconnect.
    pub const DENIED: VarInt = VarInt::from_u32(7);
    /// Someone else is using the host; the reason says who. Don't reconnect on your own.
    pub const BUSY: VarInt = VarInt::from_u32(8);
}

/// The longest [`close::REPLACED`] reason that says who took over, in bytes.
const TAKEN_OVER_MAX: usize = 200;
const TAKEN_OVER_PREFIX: &[u8] = b"by ";

/// The reason to close a session with [`close::REPLACED`] when `who` took the computer over
/// (read back with [`taken_over_by`]); a long name is cut short.
pub fn taken_over_reason(who: &str) -> Vec<u8> {
    let who = &who[..who.floor_char_boundary(TAKEN_OVER_MAX - TAKEN_OVER_PREFIX.len())];
    [TAKEN_OVER_PREFIX, who.as_bytes()].concat()
}

/// Who took the computer over, from a [`close::REPLACED`] reason (`None`: it does not say,
/// as from hosts before this was added).
pub fn taken_over_by(reason: &[u8]) -> Option<String> {
    let who = std::str::from_utf8(reason.strip_prefix(TAKEN_OVER_PREFIX)?).ok()?;
    (!who.is_empty()).then(|| who.to_string())
}

/// The host's long-lived identity: the secret key of its endpoint. Its public half is the
/// host ID that clients dial.
pub struct HostIdentity {
    key: SecretKey,
}

impl HostIdentity {
    pub fn generate() -> Self {
        Self { key: SecretKey::generate() }
    }

    /// The host ID (public key) as raw bytes.
    pub fn fingerprint(&self) -> [u8; 32] {
        *self.key.public().as_bytes()
    }

    pub fn secret_key(&self) -> SecretKey {
        self.key.clone()
    }

    pub fn load() -> Result<Self> {
        let bytes = std::fs::read(config::config_path(config::HOST_KEY)?)
            .context("host identity missing; run `rdesk host init` first")?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| anyhow!("{} is not a 32-byte key", config::HOST_KEY))?;
        Ok(Self { key: SecretKey::from_bytes(&bytes) })
    }

    pub fn save(&self) -> Result<()> {
        config::write_private(&config::config_path(config::HOST_KEY)?, &self.key.to_bytes())
    }
}

/// How often each path of a connection is pinged, the relay's included.
///
/// iroh pings a path only every 5 s. While a dead direct path is being given up, the relay
/// path is all that is left, and its pings are the only packets that keep the connection's
/// idle timer (6 s) from running out: a 5 s ping against a 6 s timeout leaves no room for a
/// lost or late one. Pinged as often as the connection, the relay keeps it alive meanwhile.
pub fn path_keep_alive(t: &TransportTuning) -> Duration {
    Duration::from_millis(t.keep_alive_ms.clamp(100, 5000))
}

/// How long a path may stay silent before it is given up, and the traffic moves to another
/// path (the relay at worst).
///
/// Until the path the traffic is on is given up, nothing is sent anywhere else: iroh's
/// default of 15 s froze the session that long. Half the connection's idle timeout leaves
/// room to move to the relay before the connection itself gives up. (The relay path keeps
/// iroh's own, longer, timeout.)
pub fn path_idle_timeout(t: &TransportTuning) -> Duration {
    Duration::from_millis((t.idle_timeout_ms.max(1000) / 2).clamp(1500, 15_000))
}

/// QUIC settings shared by both sides (iroh's defaults otherwise).
pub fn transport_config(t: &TransportTuning, is_host: bool) -> Result<QuicTransportConfig> {
    let mut mtu = MtuDiscoveryConfig::default();
    mtu.upper_bound(t.max_udp_payload.max(1200));
    let mut b = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_millis(t.keep_alive_ms.max(100)))
        .max_idle_timeout(Some(IdleTimeout::try_from(Duration::from_millis(t.idle_timeout_ms.max(1000)))?))
        .default_path_keep_alive_interval(path_keep_alive(t))
        .default_path_max_idle_timeout(path_idle_timeout(t))
        .mtu_discovery_config(Some(mtu))
        // Video frames are bursts of several hundred KB; give streams room so a
        // frame never stalls on flow control.
        .stream_receive_window(VarInt::from_u32(8 * 1024 * 1024))
        .receive_window(VarInt::from_u32(64 * 1024 * 1024))
        .send_window(64 * 1024 * 1024);
    b = if is_host {
        // Before auth the client may only open the control stream; limits are
        // raised once it authenticates (see `raise_stream_limits`).
        b.max_concurrent_bidi_streams(VarInt::from_u32(1)).max_concurrent_uni_streams(VarInt::from_u32(0))
    } else {
        // Host opens one uni stream per video frame.
        b.max_concurrent_uni_streams(VarInt::from_u32(64)).max_concurrent_bidi_streams(VarInt::from_u32(0))
    };
    use noq_proto::congestion;
    b = match t.congestion {
        Congestion::Cubic => b.congestion_controller_factory(Arc::new(congestion::CubicConfig::default())),
        Congestion::Bbr => b.congestion_controller_factory(Arc::new(congestion::Bbr3Config::default())),
        Congestion::NewReno => b.congestion_controller_factory(Arc::new(congestion::NewRenoConfig::default())),
    };
    Ok(b.build())
}

/// Called by the host after successful authentication.
pub fn raise_stream_limits(conn: &Connection) {
    conn.set_max_concurrent_bi_streams(VarInt::from_u32(32));
    conn.set_max_concurrent_uni_streams(VarInt::from_u32(8));
}

/// The relay of the server this computer is signed in to, if any.
pub fn relay_url(net: &NetworkConfig) -> Result<Option<RelayUrl>> {
    match net.relay.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(u) => {
            let with_scheme = if u.contains("://") { u.to_string() } else { format!("https://{u}") };
            Ok(Some(with_scheme.parse().with_context(|| format!("invalid relay URL {u:?}"))?))
        }
    }
}

fn relay_mode(net: &NetworkConfig) -> Result<RelayMode> {
    Ok(match relay_url(net)? {
        Some(url) => {
            let map = RelayMap::from_iter([url]);
            // The relay only lets in signed-in endpoints.
            RelayMode::Custom(match &net.token {
                Some(t) => map.with_auth_token(t.clone()),
                None => map,
            })
        }
        None => RelayMode::Disabled,
    })
}

/// Which side of a connection an endpoint is for.
#[derive(Debug, Clone, Copy)]
pub enum Role {
    /// Accepts sessions; also listens for direct connections on `port` (0 = any).
    Host { port: u16 },
    /// Dials hosts from a random port.
    Client,
}

/// How long a host waits for its port to be let go: a host stopped a moment ago (the app
/// restarting its own, a service restarting) releases its sockets only once the last of its
/// connections is dropped, a little after it said it stopped.
const PORT_RELEASE_WAIT: Duration = Duration::from_secs(3);

/// Create an endpoint. `key` is the host identity (clients pass `None`: a fresh key
/// per process, since only the host's ID matters to rdesk).
pub async fn bind(key: Option<SecretKey>, net: &NetworkConfig, t: &TransportTuning, role: Role) -> Result<Endpoint> {
    bind_via(key, net, t, role, None).await
}

/// [`bind`], with the relay reached through `uplink` (around a VPN when one has the routes).
pub async fn bind_via(
    key: Option<SecretKey>,
    net: &NetworkConfig,
    t: &TransportTuning,
    role: Role,
    uplink: Option<&Uplink>,
) -> Result<Endpoint> {
    let started = Instant::now();
    loop {
        match bind_once(key.clone(), net, t, role, uplink).await {
            Err(e) if e.downcast_ref::<PortInUse>().is_some() && started.elapsed() < PORT_RELEASE_WAIT => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Ok(ep) if started.elapsed() >= Duration::from_millis(100) => {
                tracing::info!("UDP port {} was free after {} ms", host_port(role), started.elapsed().as_millis());
                return Ok(ep);
            }
            r => return r,
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("UDP port {0} is already in use (is another rdesk host running?)")]
struct PortInUse(u16);

async fn bind_once(
    key: Option<SecretKey>,
    net: &NetworkConfig,
    t: &TransportTuning,
    role: Role,
    uplink: Option<&Uplink>,
) -> Result<Endpoint> {
    let is_host = matches!(role, Role::Host { .. });
    let mut b = Endpoint::builder(presets::Minimal)
        .relay_mode(relay_mode(net)?)
        .transport_config(transport_config(t, is_host)?);
    if let Some(k) = key {
        b = b.secret_key(k);
    }
    if let Some(u) = uplink {
        b = b.proxy_url(u.proxy_url());
    }
    let port = host_port(role);
    if is_host {
        b = b.alpns(vec![rdesk_proto::ALPN.to_vec(), rdesk_proto::ALPN_GROUP.to_vec()]);
    }
    // A host listens on its port; a client on any. Without IPv6, no IPv6 socket at all: then no
    // IPv6 address is offered for hole punching and no IPv6 path is ever tried.
    if is_host || !t.ipv6 {
        b = b.clear_ip_transports().bind_addr(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port))?;
        if t.ipv6 {
            b = b.bind_addr_with_opts(
                SocketAddrV6::new(Ipv6Addr::UNSPECIFIED, port, 0, 0),
                BindOpts::default().set_is_required(false),
            )?;
        }
    }
    b.bind().await.map_err(|e| {
        let text = format!("{e:#} {:?}", std::error::Error::source(&e));
        if port != 0 && (text.contains("10048") || text.to_lowercase().contains("in use")) {
            anyhow!(PortInUse(port))
        } else {
            anyhow!(e).context("starting the network endpoint")
        }
    })
}

fn host_port(role: Role) -> u16 {
    match role {
        Role::Host { port } => port,
        Role::Client => 0,
    }
}

/// Wait until being connected to the relay is no longer what was `said` of it (`None`: nothing
/// yet), and say what it is now: connected, or why not. A break shorter than `grace` does not
/// count: iroh connects again by itself.
pub async fn relay_change(ep: &Endpoint, said: Option<bool>, grace: Duration) -> Result<(), String> {
    let mut status = ep.home_relay_status();
    let mut down_since = None;
    loop {
        let relays = status.get();
        if relays.iter().any(|r| r.is_connected()) {
            down_since = None;
            if said != Some(true) {
                return Ok(());
            }
        } else {
            let since = *down_since.get_or_insert_with(Instant::now);
            if said != Some(false) && since.elapsed() >= grace {
                let why = relays.iter().find_map(|r| r.last_error().map(|e| format!("{e:#}")));
                return Err(why.unwrap_or_else(|| format!("no answer within {} s", grace.as_secs())));
            }
        }
        // Changes wake it; the time alone matters while the relay is away.
        let _ = tokio::time::timeout(Duration::from_secs(1), status.updated()).await;
        if ep.is_closed() {
            std::future::pending::<()>().await;
        }
    }
}

/// Wait (bounded) until the endpoint is registered with its relay. `Ok(false)` without one.
pub async fn wait_relay(ep: &Endpoint, net: &NetworkConfig, timeout: Duration) -> Result<bool> {
    if relay_url(net)?.is_none() {
        return Ok(false);
    }
    tokio::time::timeout(timeout, ep.online()).await.map_err(|_| anyhow!("relay did not answer within {timeout:?}"))?;
    Ok(true)
}

pub struct Connected {
    pub conn: Connection,
    /// The host's ID, as authenticated by this handshake.
    pub host_fingerprint: [u8; 32],
    /// TLS exporter value for this connection (auth channel binding).
    pub ek: [u8; 32],
}

/// Connect to the host `id`, through the relay and/or `direct` (`host[:port]`).
pub async fn connect(
    endpoint: &Endpoint,
    id: [u8; 32],
    direct: Option<&str>,
    net: &NetworkConfig,
    timeout: Duration,
) -> Result<Connected> {
    let direct: Vec<String> = direct.into_iter().map(str::to_string).collect();
    connect_with(endpoint, id, &direct, net, timeout).await
}

/// Like [`connect`], trying several direct addresses (what a machine reported).
/// Find hosts on the local network by mDNS and, with `advertise`, announce this one (as
/// a host with direct access and `[direct] mdns` on). Only IP addresses are announced,
/// never the relay; the service name keeps it apart from other iroh programs.
pub fn local_discovery(endpoint: &Endpoint, advertise: bool) -> Result<iroh_mdns_address_lookup::MdnsAddressLookup> {
    let mdns = iroh_mdns_address_lookup::MdnsAddressLookup::builder()
        .advertise(advertise)
        .service_name("rdesk")
        .addr_filter(iroh::address_lookup::AddrFilter::ip_only())
        .build(endpoint.id())
        .map_err(|e| anyhow!("starting mDNS: {e}"))?;
    endpoint.address_lookup().map_err(|e| anyhow!("{e}"))?.add(mdns.clone());
    Ok(mdns)
}

pub async fn connect_with(
    endpoint: &Endpoint,
    id: [u8; 32],
    direct: &[String],
    net: &NetworkConfig,
    timeout: Duration,
) -> Result<Connected> {
    connect_as(endpoint, id, direct, net, timeout, rdesk_proto::ALPN).await
}

/// Start of the error when a host is too old for a group session ([`rdesk_proto::ALPN_GROUP`]):
/// final, retrying cannot help.
pub const GROUP_UNSUPPORTED: &str = "too old for keyboard-and-mouse groups";

/// Like [`connect_with`], for the connection kind `alpn` ([`rdesk_proto::ALPN`] or
/// [`rdesk_proto::ALPN_GROUP`]).
pub async fn connect_as(
    endpoint: &Endpoint,
    id: [u8; 32],
    direct: &[String],
    net: &NetworkConfig,
    timeout: Duration,
    alpn: &[u8],
) -> Result<Connected> {
    let host =
        EndpointId::from_bytes(&id).map_err(|_| anyhow!("{} is not a valid host ID", config::format_host_id(&id)))?;
    let mut addr = EndpointAddr::new(host);
    let relay = relay_url(net)?;
    if let Some(url) = relay.clone() {
        addr = addr.with_relay_url(url);
    }
    // This computer's own addresses (with a relay, which reaches the host anyway).
    let own = if relay.is_some() { own_addrs(endpoint).await } else { Vec::new() };
    for d in direct.iter().map(|d| d.trim()).filter(|d| !d.is_empty()) {
        match resolve_all(d, rdesk_proto::DEFAULT_PORT).await {
            Ok(list) => {
                for sa in list {
                    // A host reports every address it has, virtual network adapters (VirtualBox,
                    // Hyper-V, WSL) included, and those carry the same addresses on many
                    // computers. One that is also this computer's leads here, to this
                    // computer's own host if it has one: it answers with another ID, and the
                    // connection fails instead of going through the relay.
                    if own.contains(&sa.ip()) {
                        tracing::debug!(
                            "{sa}, reported by {}, is an address of this computer: skipped",
                            host.fmt_short()
                        );
                        continue;
                    }
                    addr = addr.with_ip_addr(sa);
                }
            }
            // With a relay (or other addresses) an address is only a shortcut.
            Err(e) if relay.is_some() || direct.len() > 1 => tracing::debug!("{e:#}"),
            Err(e) => return Err(e),
        }
    }
    // No address and no relay: only a local-network lookup (mDNS) can still find it.
    if addr.is_empty() && endpoint.address_lookup().map(|l| l.is_empty()).unwrap_or(true) {
        bail!("no way to reach this computer: sign in to your rdesk server (rdesk login), or give its address");
    }
    let conn = match tokio::time::timeout(timeout, endpoint.connect(addr, alpn)).await {
        Ok(Ok(c)) => c,
        // A host that does not offer this kind of connection ends the TLS handshake with
        // "no application protocol" (alert 120): one from before groups.
        Ok(Err(e)) if alpn == rdesk_proto::ALPN_GROUP && caused_by(&e, "doesn't support any known protocol") => {
            bail!("{GROUP_UNSUPPORTED}: {} has an rdesk from before groups", host.fmt_short());
        }
        Ok(Err(e)) => {
            if wrong_peer(&e) {
                bail!(
                    "{WRONG_HOST_ID}: the computer that answered is not {} (check the ID and the address)",
                    host.fmt_short()
                );
            }
            return Err(anyhow!(e).context(format!("connecting to {}", host.fmt_short())));
        }
        Err(_) => bail!(
            "no answer from {} within {timeout:?} (is its host on? check the ID{})",
            host.fmt_short(),
            if relay.is_some() { " and the relay" } else { " and the address" }
        ),
    };
    let ek = exporter(&conn)?;
    Ok(Connected { host_fingerprint: *conn.remote_id().as_bytes(), conn, ek })
}

/// This computer's own IP addresses, loopback aside (an address given on purpose, as in
/// tests). Waits a moment for the endpoint to find them, right after it was made.
async fn own_addrs(endpoint: &Endpoint) -> Vec<std::net::IpAddr> {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        let ips: Vec<std::net::IpAddr> =
            endpoint.addr().ip_addrs().map(|a| a.ip()).filter(|ip| !ip.is_loopback()).collect();
        if !ips.is_empty() || tokio::time::Instant::now() >= deadline {
            return ips;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The computer that answered holds another ID (its certificate is not the one asked for).
/// `e`, or one of its causes, says `text`.
fn caused_by(e: &iroh::endpoint::ConnectError, text: &str) -> bool {
    let mut cause: Option<&dyn std::error::Error> = Some(e);
    while let Some(c) = cause {
        if c.to_string().contains(text) {
            return true;
        }
        cause = c.source();
    }
    false
}

fn wrong_peer(e: &iroh::endpoint::ConnectError) -> bool {
    let mut cause: Option<&dyn std::error::Error> = Some(e);
    while let Some(c) = cause {
        if c.to_string().contains("invalid peer certificate") {
            return true;
        }
        cause = c.source();
    }
    false
}

pub fn exporter(conn: &Connection) -> Result<[u8; 32]> {
    let mut ek = [0u8; 32];
    conn.export_keying_material(&mut ek, EXPORTER_LABEL, b"").map_err(|_| anyhow!("TLS exporter unavailable"))?;
    Ok(ek)
}

/// How the traffic currently flows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Direct,
    Relay,
}

impl Route {
    pub fn label(self) -> &'static str {
        match self {
            Route::Direct => "direct",
            Route::Relay => "relay",
        }
    }
}

/// RTT and route of the path carrying the traffic.
pub fn path_info(conn: &Connection) -> (Duration, Option<Route>) {
    let paths = conn.paths();
    let mut chosen = None;
    for p in paths.iter() {
        if p.is_selected() || chosen.is_none() {
            chosen = Some((p.rtt(), if p.is_relay() { Route::Relay } else { Route::Direct }));
        }
        if p.is_selected() {
            break;
        }
    }
    match chosen {
        Some((rtt, route)) => (rtt, Some(route)),
        None => (Duration::ZERO, None),
    }
}

pub fn rtt(conn: &Connection) -> Duration {
    path_info(conn).0
}

/// Why a connection ended, in words for the log: who closed it, or what gave out.
pub fn close_summary(conn: &Connection) -> String {
    match conn.close_reason() {
        None => "still open".into(),
        Some(e) => describe_close(&e),
    }
}

pub fn describe_close(e: &ConnectionError) -> String {
    match e {
        ConnectionError::TimedOut => {
            "timed out: nothing arrived from the other side, on any path, for the whole idle timeout".into()
        }
        ConnectionError::LocallyClosed => "closed on this side".into(),
        ConnectionError::ApplicationClosed(a) => {
            let what = match a.error_code {
                c if c == close::NORMAL => "normal",
                c if c == close::AUTH_FAILED => "login failed",
                c if c == close::REPLACED => "replaced by a newer session",
                c if c == close::PROTOCOL => "protocol error",
                c if c == close::SHUTDOWN => "shutting down",
                c if c == close::KICKED => "ended over there",
                c if c == close::DENIED => "denied",
                c if c == close::BUSY => "busy",
                _ => "unknown code",
            };
            format!(
                "closed by the other side ({what}, code {}): {:?}",
                a.error_code,
                String::from_utf8_lossy(&a.reason)
            )
        }
        ConnectionError::ConnectionClosed(c) => format!("the other side's QUIC closed it: {c}"),
        ConnectionError::TransportError(t) => format!("QUIC closed it on this side: {t}"),
        ConnectionError::Reset => "reset by the other side (it no longer knows this connection: restarted?)".into(),
        e => e.to_string(),
    }
}

/// One path for the log: relay or IP address, and its round-trip time.
fn describe_path(remote: &iroh::TransportAddr, rtt: Duration) -> String {
    let kind = match remote {
        iroh::TransportAddr::Relay(_) => "the relay".to_string(),
        iroh::TransportAddr::Ip(SocketAddr::V4(a)) => format!("IPv4 {a}"),
        iroh::TransportAddr::Ip(SocketAddr::V6(a)) => format!("IPv6 {a}"),
        other => format!("{other:?}"),
    };
    format!("{kind} (rtt {} ms)", rtt.as_millis())
}

/// Log every path change of `conn` until it closes (opened, chosen for the traffic, closed
/// with its loss count), then why it closed. `peer` names the other side in the lines.
///
/// A dropped session is then explained by its log alone: whether the traffic had just moved
/// to a new path, which one, and whether the connection then timed out or was closed.
pub fn log_paths(conn: &Connection, peer: &'static str) {
    use iroh::endpoint::PathEvent;
    use n0_future::StreamExt;
    let mut events = conn.path_events();
    let conn = conn.clone();
    let id = conn.stable_id();
    let rtt = |conn: &Connection, addr: &iroh::TransportAddr| {
        conn.paths().iter().find(|p| p.remote_addr() == addr).map(|p| p.rtt()).unwrap_or_default()
    };
    tokio::spawn(async move {
        let started = Instant::now();
        let at = || format!("{:.1} s", started.elapsed().as_secs_f32());
        loop {
            let ev = tokio::select! {
                ev = events.next() => ev,
                _ = conn.closed() => None,
            };
            let Some(ev) = ev else { break };
            match ev {
                PathEvent::Opened { remote_addr, .. } => tracing::info!(
                    "[conn {id:x}] {}: path to the {peer} opened: {}",
                    at(),
                    describe_path(&remote_addr, rtt(&conn, &remote_addr))
                ),
                PathEvent::Selected { remote_addr, .. } => tracing::info!(
                    "[conn {id:x}] {}: traffic to the {peer} now goes over {}",
                    at(),
                    describe_path(&remote_addr, rtt(&conn, &remote_addr))
                ),
                PathEvent::Closed { remote_addr, last_stats, .. } => tracing::info!(
                    "[conn {id:x}] {}: path to the {peer} closed: {} ({} packets sent, {} lost)",
                    at(),
                    describe_path(&remote_addr, last_stats.rtt),
                    last_stats.sent_packets,
                    last_stats.lost_packets
                ),
                _ => {}
            }
        }
        let why = conn.closed().await;
        tracing::info!("[conn {id:x}] {}: connection to the {peer} ended: {}", at(), describe_close(&why));
    });
}

/// A short description of who is on the other end, for logs.
pub fn describe_peer(conn: &Connection) -> String {
    let (_, route) = path_info(conn);
    format!("{} ({})", conn.remote_id().fmt_short(), route.map_or("?", Route::label))
}

/// Resolve `host[:port]` (IPs and hostnames).
pub async fn resolve(addr: &str, default_port: u16) -> Result<SocketAddr> {
    resolve_all(addr, default_port).await?.into_iter().next().ok_or_else(|| anyhow!("{addr} did not resolve"))
}

async fn resolve_all(addr: &str, default_port: u16) -> Result<Vec<SocketAddr>> {
    if let Ok(sa) = addr.parse::<SocketAddr>() {
        return Ok(vec![sa]);
    }
    if let Ok(ip) = addr.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        return Ok(vec![SocketAddr::new(ip, default_port)]);
    }
    let with_port = if addr.rsplit_once(':').is_some_and(|(_, p)| p.parse::<u16>().is_ok()) && !addr.contains("::") {
        addr.to_string()
    } else {
        format!("{addr}:{default_port}")
    };
    let list: Vec<SocketAddr> =
        tokio::net::lookup_host(&with_port).await.with_context(|| format!("resolving {addr}"))?.collect();
    if list.is_empty() {
        bail!("{addr} did not resolve to any address");
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resolve_forms() {
        assert_eq!(resolve("127.0.0.1", 7420).await.unwrap(), "127.0.0.1:7420".parse().unwrap());
        assert_eq!(resolve("127.0.0.1:9", 7420).await.unwrap(), "127.0.0.1:9".parse().unwrap());
        assert_eq!(resolve("::1", 7420).await.unwrap(), "[::1]:7420".parse().unwrap());
        assert_eq!(resolve("localhost:9", 7420).await.unwrap().port(), 9);
    }

    /// A host endpoint on a free local port, and that port.
    async fn local_host(alpns: Option<Vec<Vec<u8>>>) -> (Endpoint, u16) {
        let port = std::net::UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let ep = match alpns {
            None => bind(
                Some(SecretKey::generate()),
                &NetworkConfig::default(),
                &TransportTuning::default(),
                Role::Host { port },
            )
            .await
            .unwrap(),
            // A host from before groups: only the normal protocol.
            Some(alpns) => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .secret_key(SecretKey::generate())
                .alpns(alpns)
                .clear_ip_transports()
                .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
                .unwrap()
                .bind()
                .await
                .unwrap(),
        };
        (ep, port)
    }

    #[tokio::test]
    async fn a_host_accepts_both_protocols() {
        let (host, port) = local_host(None).await;
        let id = *host.id().as_bytes();
        let accept = tokio::spawn(async move {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let conn = host.accept().await.unwrap().await.unwrap();
                seen.push(conn.alpn().to_vec());
            }
            seen
        });
        let client = bind(None, &NetworkConfig::default(), &TransportTuning::default(), Role::Client).await.unwrap();
        let direct = vec![format!("127.0.0.1:{port}")];
        let net = NetworkConfig::default();
        let a = connect_as(&client, id, &direct, &net, Duration::from_secs(10), rdesk_proto::ALPN).await.unwrap();
        let b = connect_as(&client, id, &direct, &net, Duration::from_secs(10), rdesk_proto::ALPN_GROUP).await.unwrap();
        let seen = accept.await.unwrap();
        assert_eq!(seen, vec![rdesk_proto::ALPN.to_vec(), rdesk_proto::ALPN_GROUP.to_vec()]);
        drop((a, b));
    }

    #[tokio::test]
    async fn an_old_host_refuses_a_group_connection_clearly() {
        let (host, port) = local_host(Some(vec![rdesk_proto::ALPN.to_vec()])).await;
        let id = *host.id().as_bytes();
        let _accept = tokio::spawn(async move {
            let mut kept = Vec::new();
            while let Some(incoming) = host.accept().await {
                if let Ok(conn) = incoming.await {
                    kept.push(conn);
                }
            }
        });
        let client = bind(None, &NetworkConfig::default(), &TransportTuning::default(), Role::Client).await.unwrap();
        let direct = vec![format!("127.0.0.1:{port}")];
        let Err(e) = connect_as(
            &client,
            id,
            &direct,
            &NetworkConfig::default(),
            Duration::from_secs(10),
            rdesk_proto::ALPN_GROUP,
        )
        .await
        else {
            panic!("an old host let a group session in");
        };
        assert!(format!("{e:#}").starts_with(GROUP_UNSUPPORTED), "{e:#}");
    }

    #[test]
    fn taken_over_reason_round_trips() {
        let r = taken_over_reason("Ana <ana@example.com>");
        assert_eq!(taken_over_by(&r).as_deref(), Some("Ana <ana@example.com>"));
    }

    #[test]
    fn taken_over_reason_truncates_on_a_char_boundary() {
        let who = "é".repeat(150); // 300 bytes
        let r = taken_over_reason(&who);
        assert!(r.len() <= 200);
        let back = taken_over_by(&r).unwrap();
        assert!(who.starts_with(&back) && !back.is_empty());
    }

    #[test]
    fn old_hosts_reason_names_nobody() {
        assert_eq!(taken_over_by(b"replaced by a newer session"), None);
        assert_eq!(taken_over_by(b""), None);
        assert_eq!(taken_over_by(b"by "), None);
    }

    #[test]
    fn relay_urls() {
        let n = |r: &str| NetworkConfig { relay: Some(r.into()), token: None };
        assert!(relay_url(&NetworkConfig::default()).unwrap().is_none());
        assert!(relay_url(&n("  ")).unwrap().is_none());
        assert_eq!(relay_url(&n("relay.example.com")).unwrap().unwrap().as_str(), "https://relay.example.com/");
        assert_eq!(relay_url(&n("http://10.0.0.2:3340")).unwrap().unwrap().as_str(), "http://10.0.0.2:3340/");
    }

    #[test]
    fn identity_roundtrip() {
        let id = HostIdentity::generate();
        let again = HostIdentity { key: SecretKey::from_bytes(&id.key.to_bytes()) };
        assert_eq!(id.fingerprint(), again.fingerprint());
        assert!(config::parse_host_id(&config::format_host_id(&id.fingerprint())).is_ok());
    }
}
