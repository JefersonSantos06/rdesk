//! This computer's own switch for AI agents (`[agents]` in host.toml), as the running host
//! sees it: read at each login and reported to the server at each sync, and changed from a
//! session ([`rdesk_proto::ExtClient::AllowAgents`]) without restarting the host.
//!
//! Who may change it from a session: a person (never an agent) whose session has the screen,
//! the keyboard and mouse and a terminal here, that is someone who could already change it by
//! hand. The change is saved in host.toml, so it survives a restart, and logged.

use std::sync::Mutex;

use anyhow::Result;
use rdesk_common::config::{self, AgentsConfig, HostConfig};
use rdesk_proto::{Perm, Perms};

pub struct AgentsSwitch {
    now: Mutex<AgentsConfig>,
    /// Saved in host.toml when changed (not in tests that start a host without one).
    persist: bool,
    /// Wakes the sync, so the server learns the change at once.
    pub changed: tokio::sync::Notify,
}

impl AgentsSwitch {
    pub fn new(cfg: AgentsConfig, persist: bool) -> Self {
        Self { now: Mutex::new(cfg), persist, changed: tokio::sync::Notify::new() }
    }

    pub fn get(&self) -> AgentsConfig {
        *self.now.lock().unwrap()
    }

    /// Turn agents on or off here; what they may do at most stays as it was chosen.
    pub fn set_allow(&self, on: bool) -> Result<AgentsConfig> {
        let mut now = self.now.lock().unwrap();
        let mut next = *now;
        next.allow = on;
        if self.persist {
            // Only this switch changes in the file: the rest stays as it is there.
            let mut file: HostConfig = config::load_toml(config::HOST_CONFIG)?;
            file.agents.allow = on;
            config::save_toml(config::HOST_CONFIG, &file)?;
            next = file.agents;
        }
        *now = next;
        drop(now);
        self.changed.notify_one();
        Ok(next)
    }
}

/// A session with these may turn agents on or off here: it could do it by hand.
pub fn may_switch(agent: bool, perms: Perms) -> bool {
    !agent && [Perm::Screen, Perm::Input, Perm::Terminal].into_iter().all(|p| perms.has(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_person_who_could_do_it_by_hand_may_switch() {
        let full = Perms::of(&[Perm::Screen, Perm::Input, Perm::Terminal]);
        assert!(may_switch(false, full));
        assert!(!may_switch(true, full), "never an agent");
        assert!(!may_switch(false, Perms::of(&[Perm::Screen, Perm::Input])), "no terminal");
        assert!(!may_switch(false, Perms::TERMINAL), "no screen");
    }

    #[test]
    fn switching_keeps_the_ceiling_and_wakes_the_sync() {
        let s = AgentsSwitch::new(AgentsConfig { tunnel: false, ..Default::default() }, false);
        assert!(s.get().ceiling().is_none());
        let woke = s.changed.notified();
        let after = s.set_allow(true).unwrap();
        assert!(after.allow && !after.tunnel);
        assert!(!s.get().ceiling().unwrap().has(Perm::Tunnel));
        // The notification was stored for the sync's next wait.
        futures_lite_ready(woke);
    }

    fn futures_lite_ready(f: tokio::sync::futures::Notified<'_>) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async { tokio::time::timeout(std::time::Duration::from_millis(100), f).await.unwrap() });
    }
}
