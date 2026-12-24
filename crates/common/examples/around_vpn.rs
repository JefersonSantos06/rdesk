//! Does the way around a VPN work on this computer? With the VPN on:
//!
//!     cargo run -p rdesk-common --example around_vpn
//!
//! Opens sessions to a host made for the occasion, over the relay alone, as from outside:
//! with the host on the system's own routes (through the VPN) and with the host on the
//! network card. Uses the account the app is signed in with; the installed host is left alone.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use iroh::EndpointAddr;
use iroh::endpoint::presets;
use iroh::{RelayMap, RelayMode, RelayUrl};
use rdesk_common::account::Session;
use rdesk_common::config::TransportTuning;
use rdesk_common::transport::{self, Endpoint};
use rdesk_common::uplink::Uplink;

const TRIES: u32 = 5;

#[tokio::main]
async fn main() -> Result<()> {
    rdesk_common::account::install_crypto();
    let account = Session::load().context("sign in with the app first")?;
    let net = account.network();
    let url = transport::relay_url(&net)?.context("no relay")?;
    let token = net.token.context("no token")?;
    let up = Uplink::start(&[url.to_string()]).await?;
    println!("Way to the server: {:?}\n", *up.watch().borrow());

    // The other computer is not behind this VPN, so it always takes the way around.
    let client = endpoint(&url, &token, Some(&up), false).await?;
    for (name, uplink) in [("host on the system's routes", None), ("host with the way around", Some(&up))] {
        let mut worked = Vec::new();
        for _ in 0..TRIES {
            match session(&url, &token, uplink, &client).await {
                Ok(ms) => worked.push(ms),
                Err(e) => println!("  {name}: {e:#}"),
            }
        }
        println!("{name}: {} of {TRIES} sessions, {worked:?} ms", worked.len());
    }
    Ok(())
}

async fn endpoint(url: &RelayUrl, token: &str, up: Option<&Uplink>, is_host: bool) -> Result<Endpoint> {
    let map = RelayMap::from_iter([url.clone()]).with_auth_token(token);
    let mut b = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Custom(map))
        .transport_config(transport::transport_config(&TransportTuning::default(), is_host)?)
        // The relay alone.
        .clear_ip_transports();
    if is_host {
        b = b.alpns(vec![b"rdesk-vpn-check".to_vec()]);
    }
    if let Some(u) = up {
        b = b.proxy_url(u.proxy_url());
    }
    Ok(b.bind().await?)
}

/// A host comes online, a session opens and carries 256 KB from it; milliseconds in all.
async fn session(url: &RelayUrl, token: &str, up: Option<&Uplink>, client: &Endpoint) -> Result<u128> {
    let host = endpoint(url, token, up, true).await?;
    tokio::time::timeout(Duration::from_secs(5), host.online())
        .await
        .map_err(|_| anyhow!("the host did not reach the relay in 5 s"))?;
    let addr = EndpointAddr::new(host.id()).with_relay_url(url.clone());
    let started = Instant::now();
    let serving = tokio::spawn(async move {
        let conn = host.accept().await.context("closed")?.await?;
        let (mut w, mut r) = conn.accept_bi().await?;
        r.read_exact(&mut [0u8; 1]).await?;
        w.write_all(&vec![7u8; 256 * 1024]).await?;
        w.finish()?;
        conn.closed().await;
        host.close().await;
        anyhow::Ok(())
    });
    let r = tokio::time::timeout(Duration::from_secs(8), async {
        let conn = client.connect(addr, b"rdesk-vpn-check").await?;
        let (mut w, mut r) = conn.open_bi().await?;
        w.write_all(b"x").await?;
        r.read_to_end(1 << 20).await?;
        conn.close(0u32.into(), b"done");
        anyhow::Ok(started.elapsed().as_millis())
    })
    .await
    .map_err(|_| anyhow!("no session in 8 s"))
    .flatten();
    if r.is_err() {
        serving.abort();
    }
    r
}
