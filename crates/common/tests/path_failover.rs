//! A direct path that stops carrying packets in the middle of a session (what an IPv6 route
//! that works for hole punching and then black-holes looks like) must not end the session:
//! the traffic falls back to the relay, which both sides keep open.
//!
//! The setup forces exactly one direct path, through a UDP proxy that can be switched to
//! drop everything: the host listens on IPv6 loopback only and the client on IPv4 only, so
//! neither can reach the other's own addresses, and the client knows the host by the proxy.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use iroh::endpoint::presets;
use iroh::{EndpointAddr, RelayMap, RelayMode, RelayUrl};
use rdesk_common::config::TransportTuning;
use rdesk_common::transport::{self, Endpoint, Route, SecretKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

/// A relay `delay` away (each way), like the one on a VPS far from both computers.
async fn local_relay(delay: Duration) -> (iroh_relay::server::Server, RelayUrl) {
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    let mut cfg = ServerConfig::default();
    cfg.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let srv = Server::spawn(cfg).await.unwrap();
    let relay = srv.http_addr().unwrap();
    let front = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let url: RelayUrl = format!("http://{}", front.local_addr().unwrap()).parse().unwrap();
    tokio::spawn(async move {
        while let Ok((near, _)) = front.accept().await {
            let far = TcpStream::connect(relay).await.unwrap();
            let (nr, nw) = near.into_split();
            let (fr, fw) = far.into_split();
            tokio::spawn(delayed(nr, fw, delay));
            tokio::spawn(delayed(fr, nw, delay));
        }
    });
    (srv, url)
}

/// Copies `r` to `w`, every chunk `delay` after it was read.
async fn delayed(mut r: tokio::net::tcp::OwnedReadHalf, mut w: tokio::net::tcp::OwnedWriteHalf, delay: Duration) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(tokio::time::Instant, Vec<u8>)>();
    tokio::spawn(async move {
        while let Some((at, chunk)) = rx.recv().await {
            tokio::time::sleep_until(at + delay).await;
            if w.write_all(&chunk).await.is_err() {
                break;
            }
        }
    });
    let mut buf = vec![0u8; 65536];
    while let Ok(n @ 1..) = r.read(&mut buf).await {
        if tx.send((tokio::time::Instant::now(), buf[..n].to_vec())).is_err() {
            break;
        }
    }
}

/// Forwards UDP between one client (IPv4) and `host` (IPv6) until `blackhole` is set.
async fn proxy(host: SocketAddr, blackhole: Arc<AtomicBool>) -> SocketAddr {
    let front = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
    let back = Arc::new(UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap());
    let addr = front.local_addr().unwrap();
    let client = Arc::new(std::sync::Mutex::new(None::<SocketAddr>));
    let (f, b, c, bh) = (front.clone(), back.clone(), client.clone(), blackhole.clone());
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, from)) = f.recv_from(&mut buf).await {
            *c.lock().unwrap() = Some(from);
            if !bh.load(Ordering::Relaxed) {
                let _ = b.send_to(&buf[..n], host).await;
            }
        }
    });
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, _)) = back.recv_from(&mut buf).await {
            let to = *client.lock().unwrap();
            if let Some(to) = to
                && !blackhole.load(Ordering::Relaxed)
            {
                let _ = front.send_to(&buf[..n], to).await;
            }
        }
    });
    addr
}

async fn endpoint(
    t: &TransportTuning,
    url: &RelayUrl,
    bind: SocketAddr,
    key: Option<SecretKey>,
    is_host: bool,
) -> Endpoint {
    let mut b = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(RelayMap::from_iter([url.clone()])))
        .transport_config(transport::transport_config(t, is_host).unwrap())
        .clear_ip_transports();
    b = match bind {
        SocketAddr::V4(a) => b.bind_addr(a).unwrap(),
        SocketAddr::V6(a) => b.bind_addr(a).unwrap(),
    };
    if let Some(k) = key {
        b = b.secret_key(k);
    }
    if is_host {
        b = b.alpns(vec![rdesk_proto::ALPN.to_vec()]);
    }
    let ep = b.bind().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), ep.online()).await.expect("relay");
    ep
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_direct_path_falls_back_to_the_relay() {
    let frozen = direct_path_dies(&TransportTuning::default(), RELAY_DELAY).await;
    assert!(frozen < Duration::from_secs(5), "the session froze for {:.1} s", frozen.as_secs_f32());
}

/// For the record: with iroh's own per-path settings (a ping every 5 s, a silent path given
/// up after 15 s) the same loss froze the session for about 15 s. Run with `--ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn with_irohs_path_defaults_a_dead_direct_path_freezes_the_session() {
    let t = TransportTuning { keep_alive_ms: 5000, idle_timeout_ms: 30_000, ..TransportTuning::default() };
    let frozen = direct_path_dies(&t, RELAY_DELAY).await;
    assert!(frozen > Duration::from_secs(10), "the session froze for only {:.1} s", frozen.as_secs_f32());
}

/// One way, between a computer and the relay: 300 ms round trips over the relay.
const RELAY_DELAY: Duration = Duration::from_millis(75);

/// Runs a session whose direct path dies; returns how long the traffic stopped.
async fn direct_path_dies(t: &TransportTuning, relay_delay: Duration) -> Duration {
    let (_relay, url) = local_relay(relay_delay).await;
    let key = SecretKey::generate();
    let id = key.public();
    let host = endpoint(t, &url, SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0).into(), Some(key), true).await;
    let host_port = host.bound_sockets().into_iter().find(SocketAddr::is_ipv6).unwrap().port();
    let blackhole = Arc::new(AtomicBool::new(false));
    let via = proxy(SocketAddr::from((Ipv6Addr::LOCALHOST, host_port)), blackhole.clone()).await;

    // The host echoes whatever the client sends.
    let h = host.clone();
    let server = tokio::spawn(async move {
        let conn = h.accept().await.unwrap().await.unwrap();
        let (mut w, mut r) = conn.accept_bi().await.unwrap();
        let mut buf = vec![0u8; 4096];
        while let Ok(Some(n)) = r.read(&mut buf).await {
            if w.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        conn.closed().await
    });

    let client = endpoint(t, &url, SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0).into(), None, false).await;
    let addr = EndpointAddr::new(id).with_relay_url(url.clone()).with_ip_addr(via);
    let conn = client.connect(addr, rdesk_proto::ALPN).await.unwrap();
    let (mut w, mut r) = conn.open_bi().await.unwrap();

    // Steady traffic, as in a session; wait until it flows on the direct path.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        w.write_all(&[7u8; 1000]).await.unwrap();
        let mut back = [0u8; 1000];
        r.read_exact(&mut back).await.unwrap();
        if transport::path_info(&conn).1 == Some(Route::Direct) {
            break;
        }
        assert!(Instant::now() < deadline, "never went direct: {:?}", transport::path_info(&conn));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // The direct path dies. Keep sending: the session must carry on through the relay.
    blackhole.store(true, Ordering::Relaxed);
    let dead_at = Instant::now();
    let mut relayed = false;
    // The longest time without an echo: how long the session froze.
    let (mut last_echo, mut frozen) = (dead_at, Duration::ZERO);
    while dead_at.elapsed() < Duration::from_secs(20) {
        let step = async {
            w.write_all(&[7u8; 1000]).await?;
            let mut back = [0u8; 1000];
            r.read_exact(&mut back).await?;
            anyhow::Ok(())
        };
        match tokio::time::timeout(Duration::from_secs(1), step).await {
            Ok(Ok(())) => {
                frozen = frozen.max(last_echo.elapsed());
                last_echo = Instant::now();
                relayed |= transport::path_info(&conn).1 == Some(Route::Relay);
            }
            Ok(Err(e)) => panic!(
                "the session died {:.1} s after the direct path did: {e:#} (close reason {:?})",
                dead_at.elapsed().as_secs_f32(),
                conn.close_reason()
            ),
            Err(_) => {}
        }
        if let Some(why) = conn.close_reason() {
            panic!("the session died {:.1} s after the direct path did: {why}", dead_at.elapsed().as_secs_f32());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(relayed, "traffic never moved to the relay");
    eprintln!("the session froze for {:.1} s before the relay took over", frozen.as_secs_f32());
    conn.close(transport::close::NORMAL, b"bye");
    let _ = tokio::time::timeout(Duration::from_secs(3), server).await;
    frozen
}
