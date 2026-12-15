//! Turning AI agents on (or off) in a computer's own settings from here, through a short
//! session to it: what someone with its screen, keyboard and mouse and a terminal could do
//! there by hand (This computer → Security), without going there. The computer shows the
//! session like any other, asks the person there first when it always does, and logs the
//! change.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use rdesk_common::account::Session;
use rdesk_common::config::{self, ClientConfig, format_host_id, parse_host_id};
use rdesk_common::{t, tf};
use rdesk_proto::api::Machine;
use rdesk_proto::{ExtClient, Feature, Perm, Perms};

use crate::conn::{self, Cmd, ConnectOpts, Extensions, MachineTarget, TicketSource, UiEvent};

/// Long enough for the person there to answer when the computer asks first.
const WAIT: Duration = Duration::from_secs(150);

/// Whether `m` may be switched from here by its user: their access there is enough to do it
/// by hand (the computer checks it again).
pub fn may_switch(m: &Machine) -> bool {
    m.can_access && [Perm::Screen, Perm::Input, Perm::Terminal].into_iter().all(|p| m.perms.has(p))
}

enum Ev {
    Features(Vec<Feature>),
    Done(Option<Perms>),
    Notice(String),
    Ended(String),
}

/// Turn AI agents on or off on `m`, as `session`'s user. Returns what agents may do there
/// at most now (`None`: it refuses them).
/// A session to `m` as this app opens one for its own work (no picture, no clipboard): with
/// `session`'s tickets and `m`'s extra lock as saved here.
pub(crate) fn machine_opts(session: &Session, m: &Machine) -> Result<ConnectOpts> {
    let id = parse_host_id(&m.endpoint_id)?;
    let cfg: ClientConfig = config::load_toml(config::CLIENT_CONFIG).unwrap_or_default();
    // Its extra lock's login (password, SSH key), as saved here for it.
    let mut entry = cfg.hosts.get(&format_host_id(&id)).cloned().unwrap_or_default();
    entry.id = format_host_id(&id);
    let (s, machine) = (session.clone(), m.id);
    let tickets = TicketSource(Arc::new(move |client| {
        let s = s.clone();
        let f: std::pin::Pin<Box<dyn std::future::Future<Output = conn::TicketResult> + Send>> = Box::pin(async move {
            let mut api = s.api().map_err(|e| (true, format!("{e:#}")))?;
            // From a registered computer: its own limit applies too, as for any session.
            if let Some(p) = rdesk_common::account::ticket_proof(&s).await {
                api = api.with_here(p);
            }
            api.ticket(machine, &client).await.map(|(b, r)| (b, r.expires_at)).map_err(|e| (true, format!("{e:#}")))
        });
        f
    }));
    Ok(ConnectOpts {
        name: m.name.clone(),
        ask_password_in_ui: true,
        entry,
        id,
        machine: Some(MachineTarget { id: m.id, addrs: m.addrs.clone(), account: None, tickets: Some(tickets) }),
        monitor: None,
        transport: cfg.transport,
        net: session.network(),
        clipboard: false,
        // No picture: only the extensions stream is needed.
        video: false,
        extensions: Extensions { auto_quality: false, cursor_shape: false, ..Default::default() },
        device_key: None,
        audio: None,
        group: false,
    })
}

pub async fn allow_agents(session: &Session, m: &Machine, on: bool) -> Result<Option<Perms>> {
    let opts = machine_opts(session, m)?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = conn::spawn(opts, move |e| {
        let ev = match e {
            // Its own password: not asked here (a session from the app can).
            UiEvent::PasswordNeeded { reply, .. } => {
                reply.send(None);
                return;
            }
            UiEvent::Extensions(f) => Ev::Features(f),
            UiEvent::AgentsAllowed(p) => Ev::Done(p),
            UiEvent::Notice(n) => Ev::Notice(n),
            UiEvent::Fatal(why) => Ev::Ended(why),
            UiEvent::Quit => Ev::Ended(t!("the session ended", "a sessão terminou").into()),
            _ => return,
        };
        let _ = tx.send(ev);
    });
    let cmd = handle.cmd.clone();
    let r = tokio::time::timeout(WAIT, async {
        let mut asked = false;
        while let Some(ev) = rx.recv().await {
            match ev {
                Ev::Features(f) if f.contains(&Feature::AllowAgents) => {
                    asked = true;
                    let _ = cmd.send(Cmd::Ext(ExtClient::AllowAgents { on }));
                }
                Ev::Features(_) => bail!(t!(
                    "it cannot be done from here: its rdesk is older, or your access there lacks the screen, the \
                     keyboard and mouse or the terminal. Turn agents on at the computer (This computer → Security).",
                    "não dá para fazer daqui: o rdesk dele é mais antigo, ou seu acesso lá não inclui a tela, o \
                     teclado e o mouse ou o terminal. Ligue os agentes no computador (Este computador → Segurança)."
                )),
                Ev::Done(p) => return Ok(p),
                // Once asked, a notice is the computer's refusal (who may do it) or failure.
                Ev::Notice(n) if asked => bail!(n),
                Ev::Notice(_) => {}
                Ev::Ended(why) => bail!(why),
            }
        }
        Err(anyhow!(t!("the session ended", "a sessão terminou")))
    })
    .await;
    let _ = handle.cmd.send(Cmd::Quit);
    match r {
        Ok(r) => r,
        Err(_) => Err(anyhow!(tf!(
            "{} did not answer in {} s (offline, or the person there did not accept the session)",
            "{} não respondeu em {} s (desligado, ou a pessoa lá não aceitou a sessão)",
            m.name,
            WAIT.as_secs()
        ))),
    }
}
