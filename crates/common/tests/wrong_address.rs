//! An address a host reported can lead to another computer: virtual network adapters
//! (VirtualBox, Hyper-V, WSL) carry the same addresses on many computers, so the address may
//! even be the client's own computer, whose host answers with its own ID. With a relay, the
//! client must still reach the host it asked for through the relay, not give up.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use rdesk_common::config::{NetworkConfig, TransportTuning};
use rdesk_common::transport::{self, Endpoint, HostIdentity, Role};

async fn local_relay() -> (iroh_relay::server::Server, String) {
    use iroh_relay::server::{RelayConfig, Server, ServerConfig};
    let mut cfg = ServerConfig::default();
    cfg.relay = Some(RelayConfig::new((Ipv4Addr::LOCALHOST, 0)));
    let srv = Server::spawn(cfg).await.unwrap();
    let url = format!("http://{}", srv.http_addr().unwrap());
    (srv, url)
}

/// A host that accepts one connection and keeps it open.
async fn host(id: &HostIdentity, net: &NetworkConfig) -> Endpoint {
    let ep =
        transport::bind(Some(id.secret_key()), net, &TransportTuning::default(), Role::Host { port: 0 }).await.unwrap();
    if net.relay.is_some() {
        tokio::time::timeout(Duration::from_secs(5), ep.online()).await.expect("the host reached the relay");
    }
    let e = ep.clone();
    tokio::spawn(async move {
        while let Some(incoming) = e.accept().await {
            if let Ok(conn) = incoming.await {
                tokio::spawn(async move { conn.closed().await });
            }
        }
    });
    ep
}

fn loopback(ep: &Endpoint) -> String {
    let port = ep.bound_sockets().into_iter().find(SocketAddr::is_ipv4).expect("an IPv4 socket").port();
    SocketAddr::from((Ipv4Addr::LOCALHOST, port)).to_string()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reported_address_of_this_computer_does_not_reach_its_own_host() {
    let (_relay, url) = local_relay().await;
    let net = NetworkConfig { relay: Some(url), ..Default::default() };
    let wanted = HostIdentity::generate();
    let _wanted_host = host(&wanted, &net).await;
    // This computer's own host, on all its addresses.
    let own_host = host(&HostIdentity::generate(), &net).await;
    let port = own_host.bound_sockets().into_iter().find(SocketAddr::is_ipv4).expect("an IPv4 socket").port();

    let client = transport::bind(None, &net, &TransportTuning::default(), Role::Client).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), client.online()).await.expect("the client reached the relay");
    // An address of this computer (one a virtual adapter on the host's computer may carry too),
    // with the port this computer's host listens on.
    let Some(ip) = client.addr().ip_addrs().map(|a| a.ip()).find(|ip| ip.is_ipv4() && !ip.is_loopback()) else {
        eprintln!("skipped: this computer has no IPv4 address but loopback");
        return;
    };
    let reported = SocketAddr::new(ip, port).to_string();

    let start = Instant::now();
    let c = transport::connect(&client, wanted.fingerprint(), Some(&reported), &net, Duration::from_secs(10))
        .await
        .expect("reached the host through the relay");
    assert_eq!(c.host_fingerprint, wanted.fingerprint());
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_relay_another_computer_is_still_a_wrong_id() {
    let net = NetworkConfig::default();
    let other = host(&HostIdentity::generate(), &net).await;
    let client = transport::bind(None, &net, &TransportTuning::default(), Role::Client).await.unwrap();
    let wanted = HostIdentity::generate().fingerprint();
    let err = transport::connect(&client, wanted, Some(&loopback(&other)), &net, Duration::from_secs(3))
        .await
        .err()
        .expect("connected to a host with another ID");
    assert!(format!("{err:#}").starts_with(transport::WRONG_HOST_ID), "{err:#}");
}
