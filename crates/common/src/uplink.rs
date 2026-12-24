//! The host's way to its server and relay when a VPN takes every route of the computer.
//!
//! A full-tunnel VPN carries off the host's connection to the relay with everything else, and
//! what is left (no direct path, a relay connection inside a tunnel that resets or stalls
//! it) may not let anyone in. iroh has no way to say which network card its connection to the
//! relay uses, but it takes an HTTP proxy: this is one, inside the program, on loopback. It
//! opens the connections to the server on the network card itself while a VPN has the routes,
//! and as the system would otherwise.
//!
//! It is for rdesk alone (a password made at each start) and leads to the server alone, so it
//! is no way out of the VPN for anything else. A VPN may block what does not go through it (a
//! "kill switch"): the card is used only while the server answers on it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, timeout};
use url::Url;

/// How often the way is looked at (cheap: which address the system would send from).
const TICK: Duration = Duration::from_secs(3);
/// The card is tried again after this many ticks: whether it still works, or works by now.
const PROBE_TICKS: u32 = 20;
/// iroh gives a relay connection 10 s in all: the card and then the system's way fit in it.
const DIAL_TIMEOUT: Duration = Duration::from_secs(4);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
/// The network cards are listed again after this long, even if nothing seems to have changed.
const CARDS_FRESH: Duration = Duration::from_secs(60);
const MAX_HEAD: usize = 8 * 1024;

/// A VPN has the routes, and this network card leads around it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Around {
    /// The VPN's adapter, for people.
    pub vpn: String,
    /// The network card, for people.
    pub card: String,
    /// The card's number in the system.
    pub index: u32,
    /// The card's own addresses, at most one of each family.
    pub sources: Vec<IpAddr>,
}

/// How connections to the server go now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Way {
    /// No VPN in the way: as the system routes them.
    Normal,
    /// Around a VPN, on the network card.
    Around(Around),
    /// Through this VPN: the server does not answer on the network card.
    Through(String),
}

impl Way {
    /// The VPN that has the routes, if one does.
    pub fn vpn(&self) -> Option<&str> {
        match self {
            Way::Normal => None,
            Way::Around(a) => Some(&a.vpn),
            Way::Through(v) => Some(v),
        }
    }
}

/// Finds whether a VPN has the route to an address, and the card that leads around it.
pub type Finder = Arc<dyn Fn(SocketAddr) -> Option<Around> + Send + Sync>;

/// The proxy; it stops, with every connection through it, when dropped.
pub struct Uplink {
    addr: SocketAddr,
    secret: String,
    way: watch::Receiver<Way>,
    tasks: [JoinHandle<()>; 2],
}

impl Drop for Uplink {
    fn drop(&mut self) {
        for t in &self.tasks {
            t.abort();
        }
    }
}

struct Shared {
    /// The only places it leads to.
    targets: Vec<Target>,
    auth: String,
    way: watch::Sender<Way>,
}

struct Target {
    host: String,
    port: u16,
    /// The addresses its name last had: a VPN's DNS may stop answering.
    known: Mutex<Vec<SocketAddr>>,
}

impl Target {
    fn parse(url: &str) -> Result<Self> {
        let u = Url::parse(url).with_context(|| format!("{url:?} is not a server address"))?;
        let host = u.host_str().with_context(|| format!("{url:?} has no host"))?.to_ascii_lowercase();
        let port = u.port_or_known_default().with_context(|| format!("{url:?} has no port"))?;
        Ok(Self { host, port, known: Mutex::default() })
    }

    async fn addrs(&self) -> Vec<SocketAddr> {
        let host = self.host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(Ok(found)) = timeout(Duration::from_secs(3), tokio::net::lookup_host((host, self.port))).await {
            let found: Vec<_> = found.collect();
            if !found.is_empty() {
                *self.known.lock().unwrap() = found;
            }
        }
        self.known.lock().unwrap().clone()
    }
}

impl Uplink {
    /// Start it for the servers at these URLs (the relay's first: it is the one tried).
    pub async fn start(servers: &[String]) -> Result<Self> {
        Self::start_with(servers, system_finder(), TICK).await
    }

    /// [`Self::start`] with another way to find VPNs, looked at every `tick` (tests).
    pub async fn start_with(servers: &[String], finder: Finder, tick: Duration) -> Result<Self> {
        let mut targets: Vec<Target> = Vec::new();
        for s in servers {
            let t = Target::parse(s)?;
            if !targets.iter().any(|o| o.host == t.host && o.port == t.port) {
                targets.push(t);
            }
        }
        if targets.is_empty() {
            bail!("no server to reach");
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.context("opening the way to the server")?;
        let addr = listener.local_addr()?;
        let secret = hex::encode(rand::random::<[u8; 24]>());
        let auth = base64::engine::general_purpose::STANDARD.encode(format!("rdesk:{secret}"));
        let (tx, way) = watch::channel(Way::Normal);
        let shared = Arc::new(Shared { targets, auth, way: tx });
        // Known before anything is dialed: a host started with the VPN already on.
        let mut look = Look { finder, tick, next_probe: Instant::now(), failed: false };
        look.once(&shared).await;
        let looking = tokio::spawn({
            let shared = shared.clone();
            async move {
                loop {
                    tokio::time::sleep(tick).await;
                    look.once(&shared).await;
                }
            }
        });
        let serving = tokio::spawn(serve(listener, shared));
        Ok(Self { addr, secret, way, tasks: [looking, serving] })
    }

    /// For iroh and for HTTP clients; holds the password, so it is not for logs.
    pub fn proxy_url(&self) -> Url {
        Url::parse(&format!("http://rdesk:{}@{}", self.secret, self.addr)).expect("a valid address")
    }

    /// The way connections go now, and its changes.
    pub fn watch(&self) -> watch::Receiver<Way> {
        self.way.clone()
    }
}

/// Keeps [`Shared::way`] current.
struct Look {
    finder: Finder,
    tick: Duration,
    next_probe: Instant,
    /// The card did not answer the last time, after it did.
    failed: bool,
}

impl Look {
    async fn once(&mut self, shared: &Shared) {
        let target = &shared.targets[0];
        let known = target.known.lock().unwrap().clone();
        let addrs = if known.is_empty() || Instant::now() >= self.next_probe { target.addrs().await } else { known };
        // By IPv4 if it has one: the family VPNs route (they often just block IPv6).
        let Some(to) = addrs.iter().find(|a| a.is_ipv4()).or(addrs.first()).copied() else { return };
        let finder = self.finder.clone();
        let found = tokio::task::spawn_blocking(move || finder(to)).await.ok().flatten();
        let now = shared.way.borrow().clone();
        let Some(a) = found else {
            self.next_probe = Instant::now() + self.tick * PROBE_TICKS;
            self.failed = false;
            set(shared, Way::Normal);
            return;
        };
        let same = match &now {
            Way::Around(b) => *b == a,
            Way::Through(v) => *v == a.vpn,
            Way::Normal => false,
        };
        if same && Instant::now() < self.next_probe {
            return;
        }
        let works = probe(&a, &addrs, &target.host).await;
        self.next_probe = Instant::now() + self.tick * PROBE_TICKS;
        if works {
            self.failed = false;
            set(shared, Way::Around(a));
        } else if same && matches!(now, Way::Around(_)) && !self.failed {
            // Once may be a lost packet: ask again before cutting what works.
            self.failed = true;
            self.next_probe = Instant::now();
        } else {
            self.failed = false;
            set(shared, Way::Through(a.vpn));
        }
    }
}

fn set(shared: &Shared, way: Way) {
    let changed = shared.way.send_if_modified(|w| {
        let changed = *w != way;
        *w = way.clone();
        changed
    });
    if changed {
        match &way {
            Way::Normal => tracing::info!("no VPN in the way of the server"),
            Way::Around(a) => {
                tracing::info!("{} has the routes: the server is reached on {} instead", a.vpn, a.card)
            }
            Way::Through(v) => {
                tracing::warn!("{v} has the routes and the server does not answer outside it: going through it")
            }
        }
    }
}

/// Whether the server answers on the card. Any answer will do, a refusal included: a VPN that
/// blocks the card lets nothing back, or lets a connection open and then drops what it carries.
async fn probe(a: &Around, addrs: &[SocketAddr], host: &str) -> bool {
    let answers = async {
        let mut s = dial_card(a, addrs).await?.0;
        s.write_all(format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes()).await?;
        let mut b = [0u8; 16];
        match s.read(&mut b).await? {
            0 => bail!("closed without an answer"),
            _ => anyhow::Ok(()),
        }
    };
    match timeout(PROBE_TIMEOUT, answers).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            tracing::debug!("the server on {}: {e:#}", a.card);
            false
        }
        Err(_) => {
            tracing::debug!("the server on {}: no answer", a.card);
            false
        }
    }
}

async fn serve(listener: TcpListener, shared: Arc<Shared>) {
    // Ends its connections with it.
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            r = listener.accept() => match r {
                Ok((s, _)) => {
                    let shared = shared.clone();
                    open.spawn(async move {
                        if let Err(e) = tunnel(s, &shared).await {
                            tracing::debug!("way to the server: {e:#}");
                        }
                    });
                }
                Err(e) => {
                    tracing::debug!("way to the server: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            },
            Some(_) = open.join_next(), if !open.is_empty() => {}
        }
    }
}

/// One request, a CONNECT but for a server on plain HTTP: open the connection and carry it until either side ends it, or until the way
/// it took is no longer the one to take (its owner then dials again).
async fn tunnel(mut near: TcpStream, shared: &Shared) -> Result<()> {
    let head = timeout(Duration::from_secs(5), read_head(&mut near)).await.context("no request")??;
    let (target, plain) = match check(&head, shared) {
        Ok(r) => r,
        Err(status) => {
            near.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n").as_bytes()).await?;
            bail!("refused: {status}");
        }
    };
    let mut ways = shared.way.subscribe();
    let mut way = ways.borrow_and_update().clone();
    let addrs = target.addrs().await;
    let mut on_card = None;
    let mut far = None;
    if let Way::Around(a) = &way {
        match timeout(DIAL_TIMEOUT, dial_card(a, &addrs)).await.map_err(anyhow::Error::from).flatten() {
            Ok((s, source)) => {
                on_card = Some((a.index, source));
                far = Some(s);
            }
            Err(e) => {
                tracing::info!("the server on {}: {e:#}; going through {}", a.card, a.vpn);
                // Until the card is tried again.
                let through = Way::Through(a.vpn.clone());
                shared.way.send_if_modified(|w| {
                    let ours = *w == way;
                    if ours {
                        *w = through.clone();
                    }
                    ours
                });
                way = through;
            }
        }
    }
    let mut far = match far {
        Some(s) => s,
        None => match dial(&addrs).await {
            Ok(s) => s,
            Err(e) => {
                near.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n").await?;
                return Err(e);
            }
        },
    };
    let _ = near.set_nodelay(true);
    let _ = far.set_nodelay(true);
    match plain {
        Some(request) => far.write_all(request.as_bytes()).await?,
        None => near.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await?,
    }
    let stale = |new: &Way| match (&on_card, new) {
        // The card leads there with the VPN or without it.
        (Some(_), Way::Normal) => false,
        (Some((index, source)), Way::Around(a)) => a.index != *index || !a.sources.contains(source),
        (Some(_), Way::Through(_)) => true,
        (None, Way::Around(_)) => true,
        (None, new) => new.vpn() != way.vpn(),
    };
    tokio::select! {
        r = tokio::io::copy_bidirectional(&mut near, &mut far) => { r?; }
        _ = ways.wait_for(|w| stale(w)) => tracing::debug!("the way to the server changed: connecting again"),
    }
    Ok(())
}

async fn read_head(s: &mut TcpStream) -> Result<String> {
    // Byte by byte: what follows the head belongs to the connection.
    let mut head = Vec::with_capacity(512);
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            bail!("request too long");
        }
        head.push(s.read_u8().await?);
    }
    Ok(String::from_utf8(head)?)
}

/// The target of a request that may pass, or the HTTP status it is refused with. HTTP clients
/// ask a proxy for a page of a server on plain HTTP itself: then also what to send there.
fn check<'a>(head: &str, shared: &'a Shared) -> Result<(&'a Target, Option<String>), &'static str> {
    const BAD: &str = "400 Bad Request";
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (method, to) = (first.next().unwrap_or_default(), first.next().unwrap_or_default());
    let given = lines
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("proxy-authorization"))
        .and_then(|(_, v)| v.trim().strip_prefix("Basic "))
        .unwrap_or_default();
    if !bool::from(given.as_bytes().ct_eq(shared.auth.as_bytes())) {
        return Err("407 Proxy Authentication Required");
    }
    let target = |host: &str, port: u16| {
        shared.targets.iter().find(|t| t.host.eq_ignore_ascii_case(host) && t.port == port).ok_or("403 Forbidden")
    };
    if method == "CONNECT" {
        let (host, port) = to.rsplit_once(':').ok_or(BAD)?;
        return Ok((target(host, port.parse().map_err(|_| BAD)?)?, None));
    }
    let url = Url::parse(to).ok().filter(|u| u.scheme() == "http").ok_or(BAD)?;
    let to = target(url.host_str().ok_or(BAD)?, url.port_or_known_default().ok_or(BAD)?)?;
    let mut request = format!("{method} {} HTTP/1.1\r\n", &url[url::Position::BeforePath..url::Position::AfterQuery]);
    // One request per connection: the next one may be for elsewhere.
    for l in head.split("\r\n").skip(1).take_while(|l| !l.is_empty()) {
        let name = l.split(':').next().unwrap_or_default().to_ascii_lowercase();
        if !name.starts_with("proxy-") && name != "connection" {
            request += l;
            request += "\r\n";
        }
    }
    request += "Connection: close\r\n\r\n";
    Ok((to, Some(request)))
}

/// As the system routes it.
async fn dial(addrs: &[SocketAddr]) -> Result<TcpStream> {
    let mut last = anyhow!("the server's name has no address");
    for a in addrs {
        match timeout(DIAL_TIMEOUT, TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => last = anyhow!(e).context(format!("connecting to {a}")),
            Err(_) => last = anyhow!("connecting to {a}: no answer"),
        }
    }
    Err(last)
}

/// On the card, and the address of its own it used.
async fn dial_card(a: &Around, addrs: &[SocketAddr]) -> Result<(TcpStream, IpAddr)> {
    let mut last = anyhow!("{} has no address the server can be reached from", a.card);
    for to in addrs {
        let Some(from) = a.sources.iter().find(|s| s.is_ipv4() == to.is_ipv4()) else { continue };
        let r = async {
            let sock = match from {
                IpAddr::V4(ip) => {
                    let s = TcpSocket::new_v4()?;
                    s.bind(SocketAddrV4::new(*ip, 0).into())?;
                    s
                }
                IpAddr::V6(ip) => {
                    let s = TcpSocket::new_v6()?;
                    s.bind(SocketAddrV6::new(*ip, 0, 0, 0).into())?;
                    s
                }
            };
            use_card(&sock, a.index, from.is_ipv4())?;
            sock.connect(*to).await
        };
        match r.await {
            Ok(s) => return Ok((s, *from)),
            Err(e) => last = anyhow!(e).context(format!("connecting to {to}")),
        }
    }
    Err(last)
}

/// Send what this socket sends on the card `index`, whatever the routes say.
#[cfg(windows)]
fn use_card(sock: &TcpSocket, index: u32, v4: bool) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        IP_UNICAST_IF, IPPROTO_IP, IPPROTO_IPV6, IPV6_UNICAST_IF, SOCKET_ERROR, WSAGetLastError, setsockopt,
    };
    // IPv4 takes the number in network byte order, IPv6 in the computer's own.
    let (level, name, value) =
        if v4 { (IPPROTO_IP, IP_UNICAST_IF, index.to_be()) } else { (IPPROTO_IPV6, IPV6_UNICAST_IF, index) };
    let value = value.to_ne_bytes();
    // SAFETY: the socket is open for the whole call, and the pointer and length are `value`'s.
    let r = unsafe { setsockopt(sock.as_raw_socket() as usize, level, name, value.as_ptr(), value.len() as i32) };
    if r == SOCKET_ERROR {
        // SAFETY: no arguments; this thread's last socket error.
        return Err(std::io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn use_card(sock: &TcpSocket, index: u32, v4: bool) -> std::io::Result<()> {
    let (sock, index) = (socket2::SockRef::from(sock), std::num::NonZeroU32::new(index));
    if v4 { sock.bind_device_by_index_v4(index) } else { sock.bind_device_by_index_v6(index) }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn use_card(_: &TcpSocket, _: u32, _: bool) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

// ---- finding a VPN ---------------------------------------------------------------------

/// A network adapter, with what tells a card from a VPN's.
#[derive(Debug, Clone)]
struct Card {
    index: u32,
    name: String,
    ips: Vec<IpAddr>,
    /// It has a router to the rest of the world.
    gateway: bool,
    /// Backed by hardware, as far as the system tells.
    physical: bool,
    /// A tunnel by its kind or its name.
    tunnel: bool,
}

impl Card {
    fn leads_out(&self) -> bool {
        !self.tunnel && (self.gateway || self.physical) && !self.sources().is_empty()
    }

    /// Addresses that can reach a server: at most one of each family.
    fn sources(&self) -> Vec<IpAddr> {
        let v4 = self.ips.iter().find(|i| matches!(i, IpAddr::V4(v) if !v.is_link_local() && !v.is_loopback()));
        let v6 = self.ips.iter().find(|i| matches!(i, IpAddr::V6(v) if (v.segments()[0] & 0xe000) == 0x2000));
        v4.into_iter().chain(v6).copied().collect()
    }
}

/// `from` is the address the system would send from: on an adapter that is no way out by
/// itself, a VPN has the route, and the best of the cards leads around it.
fn around(cards: &[Card], from: IpAddr) -> Option<Around> {
    let used = cards.iter().find(|c| c.ips.contains(&from))?;
    if used.leads_out() || from.is_loopback() {
        return None;
    }
    let card = cards.iter().filter(|c| c.leads_out()).max_by_key(|c| (c.gateway, c.physical))?;
    Some(Around { vpn: used.name.clone(), card: card.name.clone(), index: card.index, sources: card.sources() })
}

/// The address the system would send from to reach `to`. Nothing is sent.
fn route_source(to: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = if to.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { ([0u16; 8], 0).into() };
    let s = std::net::UdpSocket::bind(any).ok()?;
    s.connect(to).ok()?;
    Some(s.local_addr().ok()?.ip())
}

/// Lists the adapters only when the system's own choice changes, or now and then.
fn system_finder() -> Finder {
    let last: Mutex<Option<(IpAddr, Instant, Option<Around>)>> = Mutex::new(None);
    Arc::new(move |to| {
        let from = route_source(to)?;
        let mut last = last.lock().unwrap();
        if let Some((ip, at, found)) = &*last
            && *ip == from
            && at.elapsed() < CARDS_FRESH
        {
            return found.clone();
        }
        let found = around(&cards(), from);
        *last = Some((from, Instant::now(), found.clone()));
        found
    })
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn cards() -> Vec<Card> {
    netdev::get_interfaces()
        .into_iter()
        .filter(|i| i.is_up() && !i.is_loopback())
        .map(|i| {
            let names = [Some(i.name.clone()), i.friendly_name.clone(), i.description.clone()];
            Card {
                index: i.index,
                ips: i.ip_addrs(),
                gateway: i.gateway.as_ref().is_some_and(|g| !g.ipv4.is_empty() || !g.ipv6.is_empty()),
                physical: i.is_physical(),
                tunnel: i.is_tun() || names.iter().flatten().any(|n| tunnel_name(n)),
                name: i.friendly_name.or(i.description).unwrap_or(i.name),
            }
        })
        .collect()
}

/// A phone's system sees to its own VPN.
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn cards() -> Vec<Card> {
    Vec::new()
}

/// An adapter some VPN made: many call themselves plain Ethernet.
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
fn tunnel_name(name: &str) -> bool {
    let n = name.to_lowercase();
    ["vpn", "wireguard", "wintun", "tap-windows", "tailscale", "zerotier"].iter().any(|w| n.contains(w))
        || ["tun", "tap", "wg", "utun", "ppp"]
            .iter()
            .any(|p| n.strip_prefix(p).is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(index: u32, ip: &str, gateway: bool, physical: bool, tunnel: bool) -> Card {
        Card { index, name: format!("card {index}"), ips: vec![ip.parse().unwrap()], gateway, physical, tunnel }
    }

    fn from(cards: &[Card], ip: &str) -> Option<u32> {
        around(cards, ip.parse().unwrap()).map(|a| a.index)
    }

    /// The computer this was made for: Ethernet, VirtualBox's and Hyper-V's own networks, and
    /// a VPN that comes and goes.
    #[test]
    fn finds_the_card_around_a_vpn() {
        let cards = [
            card(5, "192.168.56.1", false, false, false),
            card(12, "172.20.0.1", false, false, false),
            card(7, "192.168.100.9", true, true, false),
            card(30, "172.21.245.83", false, false, true),
        ];
        assert_eq!(from(&cards, "172.21.245.83"), Some(7));
        assert_eq!(from(&cards, "192.168.100.9"), None, "no VPN has the route");
        assert_eq!(from(&cards, "10.9.9.9"), None, "an address of no adapter tells nothing");
    }

    #[test]
    fn nothing_leads_around_without_a_card() {
        let vpn = card(30, "10.8.0.2", false, false, true);
        assert_eq!(from(&[vpn.clone(), card(5, "192.168.56.1", false, false, false)], "10.8.0.2"), None);
        assert_eq!(
            from(&[vpn, card(7, "169.254.3.4", false, true, false)], "10.8.0.2"),
            None,
            "a card with no network"
        );
    }

    /// A VPN may give its adapter a gateway; a bridge a computer's only way out goes by is no VPN.
    #[test]
    fn a_gateway_does_not_hide_a_vpn_nor_make_one() {
        let wifi = card(3, "192.168.0.5", true, true, false);
        assert_eq!(from(&[card(30, "10.8.0.2", true, false, true), wifi.clone()], "10.8.0.2"), Some(3));
        assert_eq!(from(&[card(9, "192.168.0.7", true, false, false), wifi], "192.168.0.7"), None);
    }

    #[test]
    fn sources_are_addresses_that_reach_the_internet() {
        let mut c = card(7, "169.254.1.1", true, true, false);
        c.ips = ["169.254.1.1", "fe80::1", "192.168.0.5", "fd00::5", "2804:1::5", "2804:1::6"]
            .iter()
            .map(|i| i.parse().unwrap())
            .collect();
        let want: Vec<IpAddr> = vec!["192.168.0.5".parse().unwrap(), "2804:1::5".parse().unwrap()];
        assert_eq!(c.sources(), want);
    }

    #[test]
    fn vpn_adapter_names() {
        for n in ["Kaspersky VPN WG Nt Adapter", "TAP-Windows Adapter V9", "wg0", "utun4", "tun0", "WireGuard Tunnel"] {
            assert!(tunnel_name(n), "{n}");
        }
        for n in ["Ethernet", "Intel(R) Ethernet Connection (2) I219-V", "Wi-Fi", "eth0", "en0", "wlan0", "Tuna"] {
            assert!(!tunnel_name(n), "{n}");
        }
    }
}
