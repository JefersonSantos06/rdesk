//! Running the host inside another program (the desktop app): start/stop, live
//! status, recent events and "disconnect the current session".

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rdesk_common::{t, tf};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::server::{self, RunOpts};

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum HostState {
    #[default]
    Stopped,
    Starting,
    /// Running; the local UDP sockets for direct connections.
    Listening(Vec<SocketAddr>),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub client: String,
    /// Where it came from: an IP for direct connections, "relay (…)" otherwise.
    pub peer: String,
    /// "key SHA256:…", "password" or "resume".
    pub method: String,
    pub since: SystemTime,
    /// Terminals open in it now.
    #[serde(default)]
    pub terminals: u32,
    /// How many of them have administrator rights.
    #[serde(default)]
    pub admin_terminals: u32,
    /// A group session that is hearing this computer's sound now.
    #[serde(default)]
    pub sound: bool,
}

impl SessionInfo {
    /// The name of a group session, with whether it hears this computer.
    pub fn group_label(&self) -> String {
        if self.sound {
            format!("{}{}", self.client, t!(" (hearing the sound)", " (ouvindo o som)"))
        } else {
            self.client.clone()
        }
    }

    /// What else is open in it, for the session bar: " · terminal", " · terminal as administrator".
    pub fn extras(&self) -> &'static str {
        if self.admin_terminals > 0 {
            t!(" · terminal as administrator", " · terminal como administrador")
        } else if self.terminals > 0 {
            t!(" · terminal", " · terminal")
        } else {
            ""
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostEvent {
    pub at: SystemTime,
    pub text: String,
    pub warning: bool,
}

/// A VPN that has this computer's routes, and how the server is reached meanwhile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VpnStatus {
    pub name: String,
    /// On the network card, outside the VPN; otherwise through it.
    pub around: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HostStatus {
    pub state: HostState,
    /// The host ID.
    pub fingerprint: Option<[u8; 32]>,
    /// `None`: no relay configured (or not known yet); `Ok(url)`: registered; `Err`: unreachable.
    pub relay: Option<Result<String, String>>,
    /// A VPN on this computer has the routes.
    #[serde(default)]
    pub vpn: Option<VpnStatus>,
    /// Registered with a server: `Ok("name on server")`, `Err` when the server refused it.
    pub registration: Option<Result<String, String>>,
    /// Asking a server to add it (not registered yet): what is happening, e.g. waiting for
    /// the owner's approval.
    pub enrollment: Option<String>,
    /// The server (its name) removed this computer while the host ran: it forgot the
    /// registration and must be registered or approved again.
    #[serde(default)]
    pub removed: Option<String>,
    pub session: Option<SessionInfo>,
    /// Keyboard-and-mouse group sessions, beside `session`.
    #[serde(default)]
    pub group: Vec<SessionInfo>,
    /// Another computer of a keyboard-and-mouse group drives this computer's pointer now.
    #[serde(default)]
    pub group_pointer_here: bool,
    /// Mail for this computer's app from keyboard-and-mouse group sessions, newest last; at
    /// most [`MAX_GROUP_MAIL`].
    #[serde(default)]
    pub group_mail: Vec<GroupMail>,
    /// Newest last; at most [`MAX_EVENTS`].
    pub events: VecDeque<HostEvent>,
}

pub const MAX_EVENTS: usize = 100;

pub const MAX_GROUP_MAIL: usize = 16;

/// Mail a group session brought for this computer's app ([`rdesk_proto::ExtClient::Group`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupMail {
    /// Numbered from 1 by this host process: the app takes each once.
    pub seq: u64,
    pub at: SystemTime,
    /// Who sent it, as the session shows them.
    pub from: String,
    /// Their account on the server (`None`: a login without it).
    pub from_user: Option<i64>,
    pub msg: rdesk_proto::GroupMsg,
}

/// Where the server writes its status; cheap to clone.
#[derive(Clone)]
pub struct Reporter {
    cell: Arc<Mutex<HostStatus>>,
    notify: Arc<dyn Fn() + Send + Sync>,
}

impl Reporter {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self { cell: Arc::new(Mutex::new(HostStatus::default())), notify: Arc::new(notify) }
    }

    /// A reporter nobody watches (command-line `host run`).
    pub fn silent() -> Self {
        Self::new(|| {})
    }

    pub fn snapshot(&self) -> HostStatus {
        self.cell.lock().unwrap().clone()
    }

    /// Take a whole status from elsewhere (the host run by the service); notifies only on change.
    pub fn replace(&self, status: HostStatus) {
        let changed = {
            let mut cell = self.cell.lock().unwrap();
            let changed = *cell != status;
            *cell = status;
            changed
        };
        if changed {
            (self.notify)();
        }
    }

    fn update(&self, f: impl FnOnce(&mut HostStatus)) {
        f(&mut self.cell.lock().unwrap());
        (self.notify)();
    }

    pub fn state(&self, s: HostState) {
        self.update(|st| st.state = s);
    }

    pub fn fingerprint(&self, fp: [u8; 32]) {
        self.update(|st| st.fingerprint = Some(fp));
    }

    pub fn relay(&self, r: Option<Result<String, String>>) {
        self.update(|st| st.relay = r);
    }

    pub fn vpn(&self, v: Option<VpnStatus>) {
        self.update(|st| st.vpn = v);
    }

    pub fn registration(&self, r: Option<Result<String, String>>) {
        self.update(|st| st.registration = r);
    }

    pub fn enrollment(&self, e: Option<String>) {
        self.update(|st| st.enrollment = e);
    }

    pub fn removed(&self, server: Option<String>) {
        self.update(|st| st.removed = server);
    }

    pub fn session(&self, s: Option<SessionInfo>) {
        self.update(|st| st.session = s);
    }

    /// The keyboard-and-mouse group sessions now.
    /// Mail from a group session for this computer's app.
    pub fn group_mail(&self, from: String, from_user: Option<i64>, msg: rdesk_proto::GroupMsg) {
        self.update(|st| {
            let seq = st.group_mail.last().map_or(1, |m| m.seq + 1);
            st.group_mail.push(GroupMail { seq, at: SystemTime::now(), from, from_user, msg });
            let extra = st.group_mail.len().saturating_sub(MAX_GROUP_MAIL);
            st.group_mail.drain(..extra);
        });
    }

    pub fn group(&self, list: Vec<SessionInfo>) {
        self.update(|st| st.group = list);
    }

    /// Another computer of a group drives this computer's pointer (`true`) or no longer does.
    /// Said only when it changes: no repaint for every input.
    pub fn group_pointer(&self, here: bool) {
        if self.snapshot().group_pointer_here != here {
            self.update(|st| st.group_pointer_here = here);
        }
    }

    /// A terminal opened (+1) or closed (-1) in the current session (`admin`: with
    /// administrator rights).
    pub fn terminal(&self, delta: i32, admin: bool) {
        self.update(|st| {
            if let Some(s) = &mut st.session {
                s.terminals = s.terminals.saturating_add_signed(delta);
                if admin {
                    s.admin_terminals = s.admin_terminals.saturating_add_signed(delta);
                }
            }
        });
    }

    /// Clear the session only if it is still `peer`'s (a newer one may have replaced it).
    pub fn session_ended(&self, peer: &str, since: SystemTime) {
        self.update(|st| {
            if st.session.as_ref().is_some_and(|s| s.peer == peer && s.since == since) {
                st.session = None;
            }
        });
    }

    pub fn event(&self, text: impl Into<String>, warning: bool) {
        let text = text.into();
        if warning {
            tracing::warn!("{text}");
        } else {
            tracing::info!("{text}");
        }
        self.update(|st| {
            st.events.push_back(HostEvent { at: SystemTime::now(), text, warning });
            while st.events.len() > MAX_EVENTS {
                st.events.pop_front();
            }
        });
    }
}

pub enum Ctl {
    Stop,
    /// End the current session; the client is told not to reconnect.
    Disconnect,
}

/// A host running on a tokio runtime, controlled from a UI.
pub struct HostHandle {
    reporter: Reporter,
    ctl: mpsc::UnboundedSender<Ctl>,
    task: tokio::task::JoinHandle<()>,
}

impl HostHandle {
    pub fn start(opts: RunOpts, rt: &tokio::runtime::Handle, reporter: Reporter) -> Self {
        let (ctl, rx) = mpsc::unbounded_channel();
        let r = reporter.clone();
        reporter.state(HostState::Starting);
        let task = rt.spawn(async move {
            match server::serve(opts, r.clone(), rx).await {
                Ok(()) => r.state(HostState::Stopped),
                Err(e) => {
                    r.event(tf!("Host stopped: {e:#}", "O host parou: {e:#}"), true);
                    r.state(HostState::Failed(format!("{e:#}")));
                }
            }
            r.session(None);
            r.relay(None);
            r.enrollment(None);
        });
        Self { reporter, ctl, task }
    }

    pub fn status(&self) -> HostStatus {
        self.reporter.snapshot()
    }

    pub fn stop(&self) {
        let _ = self.ctl.send(Ctl::Stop);
    }

    pub fn disconnect(&self) {
        let _ = self.ctl.send(Ctl::Disconnect);
    }

    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    /// Stop and wait (bounded) until the sockets are closed, e.g. before restarting.
    pub async fn shutdown(self) {
        self.stop();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), self.task).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_label_says_when_it_hears() {
        let session = |sound| SessionInfo {
            client: "Casa".into(),
            peer: String::new(),
            method: String::new(),
            since: SystemTime::now(),
            terminals: 0,
            admin_terminals: 0,
            sound,
        };
        // No test of this crate changes the language: it is English.
        assert_eq!(session(true).group_label(), "Casa (hearing the sound)");
        assert_eq!(session(false).group_label(), "Casa");
    }
}
