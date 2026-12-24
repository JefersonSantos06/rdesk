//! Keeping a registered computer in step with its server: report addresses and whether
//! it is in use, and receive revocations (who lost access) as soon as they happen, through
//! a long poll authenticated with the machine's own token.

use std::sync::Arc;
use std::time::Duration;

use rdesk_common::account::{Api, NotSignedIn, Registration};
use rdesk_common::transport::Endpoint;
use rdesk_common::uplink::{Uplink, Way};
use rdesk_common::{t, tf};
use rdesk_proto::api::AgentSync;

use crate::control::Reporter;
use crate::server::Server;

pub(crate) async fn run(
    reg: Registration,
    ep: Endpoint,
    server: Arc<Server>,
    reporter: Reporter,
    uplink: Option<Arc<Uplink>>,
) {
    let around = uplink.as_ref().map(|u| Api::via(&reg.server, Some(reg.token.clone()), u)).transpose();
    let (plain, around) = match (reg.api(), around) {
        (Ok(p), Ok(a)) => (p, a),
        (Err(e), _) | (_, Err(e)) => {
            reporter.registration(Some(Err(format!("{e:#}"))));
            return;
        }
    };
    let Some(policy) = server.ticket.clone() else { return };
    let label = tf!("{} on {}", "{} em {}", reg.name, reg.server_name);
    let mut cursor = 0;
    let mut backoff = Duration::from_secs(2);
    let mut reported_error = false;
    // The newest version offered so far (the server answers at once only for a newer one).
    let mut update_seen = String::new();
    let mut macs = Vec::new();
    let mut way = uplink.as_ref().map(|u| u.watch());
    loop {
        // Only around a VPN: otherwise the system's own settings (a proxy, say) count.
        let outside = way.as_mut().is_some_and(|w| matches!(*w.borrow_and_update(), Way::Around(_)));
        let api = around.as_ref().filter(|_| outside).unwrap_or(&plain);
        if macs.is_empty() || cursor == 0 {
            macs = tokio::task::spawn_blocking(crate::wake::local_macs).await.unwrap_or_default();
        }
        let addrs: Vec<String> = ep.addr().ip_addrs().map(|a| a.to_string()).collect();
        let sessions: Vec<_> = std::mem::take(&mut *server.records.lock().unwrap());
        let req = AgentSync {
            perms_rev: rdesk_proto::api::PERMS_REV,
            agents_rev: rdesk_proto::api::AGENTS_REV,
            agent_cap: server.agents_cap(),
            cursor,
            addrs,
            os: std::env::consts::OS.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            in_session: server.in_session().await,
            sessions,
            server_key: policy.server_keys.read().unwrap().first().map(hex::encode).unwrap_or_default(),
            direct: server.direct_on(),
            update_seen: update_seen.clone(),
            macs: macs.clone(),
        };
        // Sent again next time unless the server confirms them.
        let requeue = |server: &Server, req: AgentSync| {
            let mut q = server.records.lock().unwrap();
            let mut back = req.sessions;
            back.append(&mut q);
            *q = back;
        };
        // A session starting or ending is reported right away (the poll may be waiting).
        let reply = tokio::select! {
            r = api.agent_sync(&req) => r,
            _ = server.sync_now.notified() => {
                requeue(&server, req);
                continue;
            }
            // A VPN came or went: this poll may never hear its answer.
            _ = way_changed(&mut way) => {
                requeue(&server, req);
                continue;
            }
            // AI agents turned on or off here: the server shows it, and lets agents in, at once.
            _ = server.agents_changed().notified() => {
                requeue(&server, req);
                continue;
            }
        };
        match reply {
            Ok(reply) => {
                {
                    let mut map = policy.revoked.write().unwrap();
                    map.clear();
                    map.extend(reply.revocations.iter().map(|r| (r.user_id, r.before)));
                }
                // Key rotation: trust what the server lists (current first) and remember it.
                let keys: Vec<[u8; 32]> = reply
                    .server_keys
                    .iter()
                    .filter_map(|k| hex::decode(k).ok().and_then(|b| b.try_into().ok()))
                    .collect();
                if !keys.is_empty() && *policy.server_keys.read().unwrap() != keys {
                    *policy.server_keys.write().unwrap() = keys.clone();
                    if let Some(mut r) = Registration::load()
                        && r.server_key != hex::encode(keys[0])
                    {
                        r.server_key = hex::encode(keys[0]);
                        let _ = r.save();
                        reporter.event(
                            t!(
                                "The server's ticket key changed (rotation)",
                                "A chave de tickets do servidor mudou (rotação)"
                            ),
                            false,
                        );
                    }
                }
                server.enforce_revocations().await;
                // Keep the server's limit on the app here (it also applies on the local network).
                if let Some(mut r) = Registration::load()
                    && r.opens_sessions != reply.machine.opens_sessions
                {
                    r.opens_sessions = reply.machine.opens_sessions;
                    let _ = r.save();
                }
                for w in reply.wake {
                    let sent = tokio::task::spawn_blocking(move || crate::wake::send(&w)).await.unwrap_or(0);
                    reporter.event(
                        tf!(
                            "Sent Wake-on-LAN packets for a computer on this network ({sent})",
                            "Pacotes Wake-on-LAN enviados para um computador desta rede ({sent})"
                        ),
                        false,
                    );
                }
                if let Some(offer) = reply.update
                    && offer.version != update_seen
                {
                    update_seen = offer.version.clone();
                    crate::update::offered(offer, &server, &reporter);
                }
                if cursor == 0 || reported_error {
                    reporter.registration(Some(Ok(label.clone())));
                    reported_error = false;
                }
                cursor = reply.cursor;
                backoff = Duration::from_secs(2);
            }
            Err(e) if e.downcast_ref::<NotSignedIn>().is_some() => {
                // Removed from the server: its tickets stop counting (also those issued
                // before, which last up to 12 h), and whoever it let in is let go.
                policy.server_keys.write().unwrap().clear();
                server.enforce_revocations().await;
                reporter.event(
                    tf!(
                        "{} removed this computer ({e:#}): it must be registered or approved again",
                        "{} removeu este computador ({e:#}): ele precisa ser cadastrado ou aprovado de novo",
                        reg.server_name
                    ),
                    true,
                );
                reporter.registration(None);
                reporter.removed(Some(reg.server_name.clone()));
                // Unless it was registered again meanwhile (a new token on disk).
                if Registration::load().is_some_and(|r| r.token == reg.token) {
                    let _ = Registration::clear();
                }
                return;
            }
            Err(e) => {
                requeue(&server, req);
                // Server unreachable: tickets already issued keep working (up to 12 h).
                if !reported_error {
                    reporter.event(
                        tf!("Cannot reach the rdesk server: {e:#}", "Não foi possível acessar o servidor rdesk: {e:#}"),
                        true,
                    );
                    reporter.registration(Some(Err(tf!("server unreachable: {e:#}", "servidor inacessível: {e:#}"))));
                    reported_error = true;
                }
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    }
}

async fn way_changed(way: &mut Option<tokio::sync::watch::Receiver<Way>>) {
    if let Some(w) = way
        && w.changed().await.is_ok()
    {
        return;
    }
    std::future::pending().await
}
