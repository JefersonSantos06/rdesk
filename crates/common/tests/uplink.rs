//! The host's way to its server when a VPN takes every route: through the network card when
//! that works, through the VPN when it does not, and nothing but the server either way.
//!
//! No VPN is needed here: the "card" is a second loopback address (127.0.0.2), so the server
//! sees which way a connection came.

// A Mac has no 127.0.0.2 unless it is added.
#![cfg(not(target_os = "macos"))]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rdesk_common::uplink::{Around, Finder, Uplink, Way};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const CARD: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

/// Answers whatever it reads with the address the connection came from. With `card_dead` it
/// accepts connections from the card and never says a word on them.
async fn server(card_dead: Arc<AtomicBool>) -> SocketAddr {
    let l = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, from)) = l.accept().await {
            let dead = card_dead.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                while let Ok(1..) = s.read(&mut buf).await {
                    if dead.load(Ordering::Relaxed) && from.ip() == IpAddr::V4(CARD) {
                        continue;
                    }
                    if s.write_all(format!("{}\n", from.ip()).as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
    (Ipv4Addr::LOCALHOST, port).into()
}

/// The loopback card, which every system numbers itself.
fn around() -> Around {
    Around { vpn: "Test VPN".into(), card: "Test card".into(), index: loopback_index(), sources: vec![CARD.into()] }
}

fn loopback_index() -> u32 {
    netdev::get_interfaces().iter().find(|i| i.is_loopback()).expect("a loopback interface").index
}

/// A finder whose answer the test changes.
fn finder(now: Arc<Mutex<Option<Around>>>) -> Finder {
    Arc::new(move |_| now.lock().unwrap().clone())
}

async fn uplink(server: SocketAddr, vpn: &Arc<Mutex<Option<Around>>>) -> Uplink {
    Uplink::start_with(&[format!("https://{server}")], finder(vpn.clone()), Duration::from_millis(200)).await.unwrap()
}

/// CONNECT through the uplink; the status line and the open connection.
async fn connect(up: &Uplink, target: &str, auth: bool) -> (String, TcpStream) {
    let url = up.proxy_url();
    let mut s = TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).await.unwrap();
    let auth = match auth {
        true => {
            use base64::Engine;
            let c = format!("{}:{}", url.username(), url.password().unwrap());
            format!("Proxy-Authorization: Basic {}\r\n", base64::engine::general_purpose::STANDARD.encode(c))
        }
        false => String::new(),
    };
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth}\r\n").as_bytes()).await.unwrap();
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut b = [0u8];
        if s.read(&mut b).await.unwrap() == 0 {
            break;
        }
        head.push(b[0]);
    }
    (String::from_utf8(head).unwrap().lines().next().unwrap_or_default().to_string(), s)
}

/// The address the server sees on a new connection through the uplink.
async fn seen_from(up: &Uplink, server: SocketAddr) -> (String, TcpStream) {
    let (status, mut s) = connect(up, &server.to_string(), true).await;
    assert!(status.contains("200"), "{status}");
    (ask(&mut s).await.expect("an answer"), s)
}

async fn ask(s: &mut TcpStream) -> Option<String> {
    s.write_all(b"hi").await.ok()?;
    let mut buf = [0u8; 64];
    match tokio::time::timeout(Duration::from_secs(3), s.read(&mut buf)).await {
        Ok(Ok(n @ 1..)) => Some(String::from_utf8_lossy(&buf[..n]).trim().to_string()),
        _ => None,
    }
}

async fn until(up: &Uplink, what: &str, ok: impl Fn(&Way) -> bool) {
    let mut w = up.watch();
    tokio::time::timeout(Duration::from_secs(20), w.wait_for(ok))
        .await
        .unwrap_or_else(|_| panic!("never {what}"))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_vpn_the_system_picks_the_way() {
    let srv = server(Default::default()).await;
    let up = uplink(srv, &Default::default()).await;
    assert_eq!(seen_from(&up, srv).await.0, "127.0.0.1");
    assert_eq!(*up.watch().borrow(), Way::Normal);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vpn_that_comes_up_is_gone_around() {
    let srv = server(Default::default()).await;
    let vpn = Arc::new(Mutex::new(None));
    let up = uplink(srv, &vpn).await;
    let (_, mut old) = seen_from(&up, srv).await;

    *vpn.lock().unwrap() = Some(around());
    until(&up, "around the VPN", |w| matches!(w, Way::Around(_))).await;
    // The connection from before is cut, so its owner dials again, now through the card.
    let mut b = [0u8; 8];
    let cut =
        tokio::time::timeout(Duration::from_secs(3), old.read(&mut b)).await.expect("the old connection was kept");
    assert!(matches!(cut, Ok(0) | Err(_)), "{cut:?}");
    let (from, mut held) = seen_from(&up, srv).await;
    assert_eq!(from, "127.0.0.2");

    // The VPN goes away: a connection on the card needs no change.
    *vpn.lock().unwrap() = None;
    until(&up, "back to normal", |w| *w == Way::Normal).await;
    assert_eq!(ask(&mut held).await.as_deref(), Some("127.0.0.2"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_the_vpn_blocks_leaves_the_way_through_the_vpn() {
    let dead = Arc::new(AtomicBool::new(true));
    let srv = server(dead.clone()).await;
    let vpn = Arc::new(Mutex::new(Some(around())));
    let up = uplink(srv, &vpn).await;
    assert_eq!(seen_from(&up, srv).await.0, "127.0.0.1", "a silent card must not be used");
    assert!(matches!(&*up.watch().borrow(), Way::Through(v) if v == "Test VPN"));

    // It opens later (the VPN's kill switch turned off): the card is used without a restart.
    dead.store(false, Ordering::Relaxed);
    until(&up, "around the VPN", |w| matches!(w, Way::Around(_))).await;
    assert_eq!(seen_from(&up, srv).await.0, "127.0.0.2");

    // And closes again.
    dead.store(true, Ordering::Relaxed);
    until(&up, "through the VPN", |w| matches!(w, Way::Through(_))).await;
    assert_eq!(seen_from(&up, srv).await.0, "127.0.0.1");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_that_is_gone_does_not_stop_a_connection() {
    let srv = server(Default::default()).await;
    let gone = Around { sources: vec![Ipv4Addr::new(192, 0, 2, 1).into()], ..around() };
    let up = uplink(srv, &Arc::new(Mutex::new(Some(gone)))).await;
    assert_eq!(seen_from(&up, srv).await.0, "127.0.0.1");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_rdesk_and_only_to_the_server() {
    let srv = server(Default::default()).await;
    let other = server(Default::default()).await;
    let up = uplink(srv, &Default::default()).await;
    assert!(connect(&up, &srv.to_string(), false).await.0.contains("407"));
    assert!(connect(&up, &other.to_string(), true).await.0.contains("403"));
    assert!(up.proxy_url().host_str() == Some("127.0.0.1"));
}

/// A server on plain HTTP: clients ask the proxy for the page itself, not for a connection.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_on_plain_http() {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let addr = l.local_addr().unwrap();
    let got = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut buf = vec![0u8; 4096];
        let n = s.read(&mut buf).await.unwrap();
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await.unwrap();
        String::from_utf8_lossy(&buf[..n]).to_string()
    });
    let servers = [format!("http://{addr}")];
    let up = Uplink::start_with(&servers, finder(Default::default()), Duration::from_secs(60)).await.unwrap();
    rdesk_common::account::install_crypto();
    let http = reqwest::Client::builder().proxy(reqwest::Proxy::all(up.proxy_url()).unwrap()).build().unwrap();
    assert_eq!(http.get(format!("http://{addr}/a?b=c")).send().await.unwrap().text().await.unwrap(), "ok");
    let got = got.await.unwrap();
    assert!(got.starts_with("GET /a?b=c HTTP/1.1\r\n"), "{got}");
    assert!(!got.to_lowercase().contains("proxy-"), "the password went to the server: {got}");
}

/// iroh's relay connection and rdesk's sessions over it, through the uplink.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_over_the_relay_survives_a_vpn_coming_up() {
    use iroh::Watcher;
    use iroh::endpoint::presets;
    use iroh::{EndpointAddr, RelayMap, RelayMode, RelayUrl};
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    use rdesk_common::config::TransportTuning;
    use rdesk_common::transport::{self, Endpoint};

    let mut cfg = ServerConfig::default();
    cfg.relay = Some(RelayConfig::new((Ipv4Addr::UNSPECIFIED, 0)));
    let relay = Server::spawn(cfg).await.unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, relay.http_addr().unwrap().port()));
    let url: RelayUrl = format!("http://{addr}").parse().unwrap();

    let vpn = Arc::new(Mutex::new(None));
    let up = Uplink::start_with(&[url.to_string()], finder(vpn.clone()), Duration::from_millis(200)).await.unwrap();
    // Neither has an IP transport: the relay is the only way.
    let make = |is_host: bool, proxy: Option<url::Url>| {
        let mut b = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Custom(RelayMap::from_iter([url.clone()])))
            .transport_config(transport::transport_config(&TransportTuning::default(), is_host).unwrap())
            .clear_ip_transports();
        if is_host {
            b = b.alpns(vec![rdesk_proto::ALPN.to_vec()]);
        }
        if let Some(p) = proxy {
            b = b.proxy_url(p);
        }
        b
    };
    let host = make(true, Some(up.proxy_url())).bind().await.unwrap();
    let client = make(false, None).bind().await.unwrap();
    for (who, ep) in [("client", &client), ("host", &host)] {
        let online = tokio::time::timeout(Duration::from_secs(10), ep.online()).await;
        assert!(online.is_ok(), "the {who} did not reach the relay: {:?}", ep.home_relay_status().get());
    }
    let id = host.id();
    let accept = tokio::spawn(async move {
        let conn = host.accept().await.unwrap().await.unwrap();
        let (mut w, mut r) = conn.accept_bi().await.unwrap();
        let mut b = [0u8; 1];
        while r.read_exact(&mut b).await.is_ok() {
            if w.write_all(&b).await.is_err() {
                break;
            }
        }
        (conn, host)
    });
    let conn = client.connect(EndpointAddr::new(id).with_relay_url(url.clone()), rdesk_proto::ALPN).await.unwrap();
    let (mut w, mut r) = conn.open_bi().await.unwrap();
    let mut b = [0u8; 1];
    w.write_all(b"a").await.unwrap();
    r.read_exact(&mut b).await.unwrap();

    *vpn.lock().unwrap() = Some(around());
    until(&up, "around the VPN", |w| matches!(w, Way::Around(_))).await;
    w.write_all(b"b").await.unwrap();
    tokio::time::timeout(Duration::from_secs(6), r.read_exact(&mut b)).await.expect("the session froze").unwrap();
    assert_eq!(&b, b"b");
    accept.abort();
}

/// The app hears of a relay lost while the host runs, not only of one missing at its start.
#[tokio::test(flavor = "multi_thread")]
async fn a_relay_lost_later_is_noticed() {
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    use rdesk_common::config::{NetworkConfig, TransportTuning};
    use rdesk_common::transport::{self, Role};

    let mut cfg = ServerConfig::default();
    cfg.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let relay = Server::spawn(cfg).await.unwrap();
    let net = NetworkConfig { relay: Some(format!("http://{}", relay.http_addr().unwrap())), token: None };
    let ep = transport::bind(None, &net, &TransportTuning::default(), Role::Client).await.unwrap();
    let wait = Duration::from_secs(15);
    // The first connection waits for iroh to choose its relay.
    assert_eq!(tokio::time::timeout(wait, transport::relay_change(&ep, None, wait)).await.unwrap(), Ok(()));
    let grace = Duration::from_secs(1);
    relay.shutdown().await.unwrap();
    assert!(tokio::time::timeout(wait, transport::relay_change(&ep, Some(true), grace)).await.unwrap().is_err());
}
