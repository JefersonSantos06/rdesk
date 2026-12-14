//! The host's side of access tickets: is this ticket from our server, for this machine,
//! for the endpoint on the other end of the connection, still valid and not revoked?

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use anyhow::{Result, bail};
use rdesk_proto::ticket::{AgentMark, CLOCK_SKEW_SECS, SignedTicket, TICKET_MAX_SECS, TicketClaims};
use rdesk_proto::{Access, Perms};

/// Who a ticket let in (kept with the session for revocations and display).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketUser {
    pub user_id: i64,
    pub email: String,
    pub name: String,
    pub issued_at: i64,
    pub expires_at: i64,
    /// What the ticket allows (the coarse view of `perms`).
    pub access: Access,
    pub perms: Perms,
    /// Ask the person at the computer first, whatever this computer's own setting.
    pub ask: bool,
    /// An AI agent of the user's (an agent key), not the user in person.
    pub agent: Option<AgentMark>,
}

impl TicketUser {
    /// The person ("Ana <ana@example.com>"), or "AI agent CI of Ana <ana@example.com>".
    pub fn label(&self) -> String {
        let person = if self.name.is_empty() { self.email.clone() } else { format!("{} <{}>", self.name, self.email) };
        match &self.agent {
            Some(a) => crate::tf!("AI agent {} of {person}", "agente de IA {} de {person}", a.name),
            None => person,
        }
    }

    /// Who it is for "one session at a time": the user, or one of their agents.
    pub fn identity(&self) -> (i64, Option<i64>) {
        (self.user_id, self.agent.as_ref().map(|a| a.id))
    }
}

/// `user_id` → tickets issued at or before this time are void.
pub type Revocations = Arc<RwLock<HashMap<i64, i64>>>;

/// The server's ticket-signing keys: the current one, and the previous one for a while
/// after a rotation (updated by the sync).
pub type ServerKeys = Arc<RwLock<Vec<[u8; 32]>>>;

#[derive(Clone)]
pub struct TicketPolicy {
    pub server_keys: ServerKeys,
    /// This machine's ID.
    pub machine: [u8; 32],
    pub revoked: Revocations,
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

impl TicketPolicy {
    /// Check a ticket presented by the endpoint `client`.
    pub fn verify(&self, bytes: &[u8], client: &[u8; 32]) -> Result<TicketUser> {
        let Ok(t) = SignedTicket::from_bytes(bytes) else { bail!("malformed ticket") };
        let sig = iroh::Signature::from_bytes(&t.signature);
        let msg = SignedTicket::signed_message(&t.claims);
        let signed = self
            .server_keys
            .read()
            .unwrap()
            .iter()
            .any(|k| iroh::PublicKey::from_bytes(k).is_ok_and(|key| key.verify(&msg, &sig).is_ok()));
        if self.removed() {
            bail!("this computer was removed from its rdesk server");
        }
        if !signed {
            bail!("the ticket was not signed by this computer's rdesk server");
        }
        let Ok(c) = TicketClaims::from_bytes(&t.claims) else { bail!("malformed ticket") };
        if c.machine != self.machine {
            bail!("the ticket is for another computer");
        }
        if &c.client != client {
            bail!("the ticket was issued to another connection");
        }
        let t = now();
        if c.expires_at < t - CLOCK_SKEW_SECS || c.issued_at > t + CLOCK_SKEW_SECS {
            bail!("the ticket expired: ask the server for a new one");
        }
        if c.expires_at - c.issued_at > TICKET_MAX_SECS {
            bail!("the ticket lasts too long");
        }
        let role = Perms::read_ticket(&c.role);
        let (perms, ask) = (role.perms, role.ask);
        let user = TicketUser {
            user_id: c.user_id,
            email: c.user_email,
            name: c.user_name,
            issued_at: c.issued_at,
            expires_at: c.expires_at,
            access: perms.access(),
            perms,
            ask,
            agent: role.agent,
        };
        if user.perms.is_none() {
            bail!("the ticket allows nothing");
        }
        if self.is_revoked(&user) {
            bail!("your access to this computer was removed");
        }
        Ok(user)
    }

    /// The server removed this computer: it trusts no key of it any more, so no ticket
    /// counts (also those issued before).
    pub fn removed(&self) -> bool {
        self.server_keys.read().unwrap().is_empty()
    }

    /// Revoked, or expired since (a reconnect must not outlive the ticket), or the computer
    /// was removed from the server.
    pub fn is_revoked(&self, u: &TicketUser) -> bool {
        let list = self.revoked.read().unwrap();
        let void = |id: i64| list.get(&id).is_some_and(|before| u.issued_at <= *before);
        // An agent goes with its user's access, and also with its own key.
        let revoked = void(u.user_id) || u.agent.as_ref().is_some_and(|a| void(a.revocation_id()));
        revoked || u.expires_at < now() - CLOCK_SKEW_SECS || self.removed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn issue(server: &iroh::SecretKey, machine: [u8; 32], client: [u8; 32], issued: i64, user_id: i64) -> Vec<u8> {
        issue_with(server, machine, client, issued, user_id, "screen,input,files")
    }

    fn issue_with(
        server: &iroh::SecretKey,
        machine: [u8; 32],
        client: [u8; 32],
        issued: i64,
        user_id: i64,
        role: &str,
    ) -> Vec<u8> {
        let claims = TicketClaims {
            ticket_id: [0; 16],
            machine,
            client,
            user_id,
            user_email: "ana@example.com".into(),
            user_name: "Ana".into(),
            role: role.into(),
            issued_at: issued,
            expires_at: issued + 3600,
        }
        .to_bytes();
        let sig = server.sign(&SignedTicket::signed_message(&claims));
        SignedTicket { claims, signature: sig.to_bytes() }.to_bytes()
    }

    #[test]
    fn access_and_rotated_keys() {
        let (old, new) = (iroh::SecretKey::generate(), iroh::SecretKey::generate());
        let (machine, client) = ([1u8; 32], [2u8; 32]);
        let p = TicketPolicy {
            server_keys: Arc::new(RwLock::new(vec![*new.public().as_bytes(), *old.public().as_bytes()])),
            machine,
            revoked: Default::default(),
        };
        let t = now();
        assert_eq!(p.verify(&issue_with(&new, machine, client, t, 1, "screen"), &client).unwrap().access, Access::VIEW);
        assert_eq!(p.verify(&issue_with(&old, machine, client, t, 1, "files"), &client).unwrap().access, Access::FILES);
        assert_eq!(
            p.verify(&issue_with(&new, machine, client, t, 1, "control"), &client).unwrap().access,
            Access::FULL
        );
        assert!(p.verify(&issue_with(&new, machine, client, t, 1, ""), &client).is_err(), "nothing allowed");
        // After the grace period only the new key remains.
        p.server_keys.write().unwrap().truncate(1);
        assert!(p.verify(&issue(&old, machine, client, t, 1), &client).is_err());
        // Removed from the server: no ticket counts, also one a session already holds.
        let held = p.verify(&issue(&new, machine, client, t, 1), &client).unwrap();
        p.server_keys.write().unwrap().clear();
        assert!(p.removed() && p.is_revoked(&held));
        let e = p.verify(&issue(&new, machine, client, t, 1), &client).unwrap_err();
        assert!(e.to_string().contains("removed"), "{e}");
    }

    #[test]
    fn checks() {
        let server = iroh::SecretKey::generate();
        let other = iroh::SecretKey::generate();
        let (machine, client) = ([1u8; 32], [2u8; 32]);
        let p = TicketPolicy {
            server_keys: Arc::new(RwLock::new(vec![*server.public().as_bytes()])),
            machine,
            revoked: Default::default(),
        };
        let t = now();
        let ok = issue(&server, machine, client, t, 7);
        assert_eq!(p.verify(&ok, &client).unwrap().email, "ana@example.com");
        assert!(p.verify(&ok, &[3; 32]).is_err(), "bound to the client endpoint");
        assert!(p.verify(&issue(&server, [9; 32], client, t, 7), &client).is_err(), "bound to the machine");
        assert!(p.verify(&issue(&other, machine, client, t, 7), &client).is_err(), "signed by our server only");
        assert!(p.verify(&issue(&server, machine, client, t - 7200, 7), &client).is_err(), "expired");
        let mut tampered = ok.clone();
        let n = tampered.len();
        tampered[n / 2] ^= 1;
        assert!(p.verify(&tampered, &client).is_err());

        p.revoked.write().unwrap().insert(7, t);
        assert!(p.verify(&ok, &client).is_err(), "revoked");
        assert!(p.verify(&issue(&server, machine, client, t + 1, 7), &client).is_ok(), "a newer ticket works");
        assert!(p.verify(&issue(&server, machine, client, t, 8), &client).is_ok(), "other users unaffected");
    }

    #[test]
    fn agents() {
        let server = iroh::SecretKey::generate();
        let (machine, client) = ([1u8; 32], [2u8; 32]);
        let p = TicketPolicy {
            server_keys: Arc::new(RwLock::new(vec![*server.public().as_bytes()])),
            machine,
            revoked: Default::default(),
        };
        let t = now();
        let mark = AgentMark { id: 3, name: "CI".into() };
        let role = Perms::ALL.agent_ticket_text(false, &mark);
        let u = p.verify(&issue_with(&server, machine, client, t, 7, &role), &client).unwrap();
        assert_eq!(u.agent, Some(mark.clone()));
        assert_eq!(u.perms, Perms::AGENT_MAX);
        assert!(u.label().contains("CI") && u.label().contains("ana@example.com"), "{}", u.label());
        assert_ne!(u.identity(), (7, None), "not the same as its user in person");
        // Its own key revoked: the agent is out, its user is not.
        p.revoked.write().unwrap().insert(mark.revocation_id(), t);
        assert!(p.is_revoked(&u));
        assert!(p.verify(&issue(&server, machine, client, t, 7), &client).is_ok());
        // Its user's access revoked: the agent is out too.
        p.revoked.write().unwrap().clear();
        p.revoked.write().unwrap().insert(7, t);
        assert!(p.is_revoked(&u));
    }
}
