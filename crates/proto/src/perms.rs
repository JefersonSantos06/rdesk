//! Fine-grained permissions: what a session may do on a computer ([`Perms`]), and what a
//! member may do in a group ([`GroupPerms`]).
//!
//! [`crate::Access`] stays the coarse view (screen, input, files, terminal) that the
//! handshake and older apps know; [`Perms`] is what the server grants and the host enforces.
//!
//! Both travel and are stored as text: comma-separated words (`"screen,input,clipboard"`).
//! Unknown words are ignored, so a newer server can name permissions an older reader skips.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Access;
use crate::ticket::AgentMark;

/// One thing a session may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Perm {
    /// See the screen.
    Screen,
    /// Keyboard and mouse.
    Input,
    /// Copy and paste between both sides.
    Clipboard,
    /// Browse the computer's files and copy them from it.
    Download,
    /// Send files to it.
    Upload,
    /// A shell as the signed-in user.
    Terminal,
    /// A shell with administrator rights (Windows).
    AdminTerminal,
    /// Port tunnels to services on its network.
    Tunnel,
    /// The computer's sound.
    Audio,
    /// Restart it (also in safe mode).
    Power,
    /// Lock it, now or when the session ends.
    Lock,
    /// Black out its screen for whoever is there, and block its own keyboard and mouse.
    Privacy,
}

impl Perm {
    pub const ALL: [Perm; 12] = [
        Perm::Screen,
        Perm::Input,
        Perm::Clipboard,
        Perm::Download,
        Perm::Upload,
        Perm::Terminal,
        Perm::AdminTerminal,
        Perm::Tunnel,
        Perm::Audio,
        Perm::Power,
        Perm::Lock,
        Perm::Privacy,
    ];

    const fn bit(self) -> u32 {
        1 << self as u32
    }

    /// The word for it in texts and tickets.
    pub fn word(self) -> &'static str {
        match self {
            Perm::Screen => "screen",
            Perm::Input => "input",
            Perm::Clipboard => "clipboard",
            Perm::Download => "download",
            Perm::Upload => "upload",
            Perm::Terminal => "terminal",
            Perm::AdminTerminal => "admin-terminal",
            Perm::Tunnel => "tunnel",
            Perm::Audio => "audio",
            Perm::Power => "power",
            Perm::Lock => "lock",
            Perm::Privacy => "privacy",
        }
    }

    pub fn from_word(w: &str) -> Option<Perm> {
        Perm::ALL.into_iter().find(|p| p.word() == w)
    }

    /// In English (see `rdesk_common::i18n::perm_label` for the translated one).
    pub fn label(self) -> &'static str {
        match self {
            Perm::Screen => "see the screen",
            Perm::Input => "keyboard and mouse",
            Perm::Clipboard => "clipboard",
            Perm::Download => "copy files from it",
            Perm::Upload => "send files to it",
            Perm::Terminal => "terminal",
            Perm::AdminTerminal => "administrator terminal",
            Perm::Tunnel => "port tunnels",
            Perm::Audio => "sound",
            Perm::Power => "restart",
            Perm::Lock => "lock",
            Perm::Privacy => "privacy mode and blocking its keyboard",
        }
    }
}

/// A set of [`Perm`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Perms(u32);

/// Tickets from servers that know [`Perms`] start with this word. Without it a ticket is
/// read the way hosts before them read it (see [`Perms::from_access`]).
const TICKET_V2: &str = "v2";
/// In a ticket: ask the person at the computer before the session starts, whatever the
/// host's own setting.
const TICKET_ASK: &str = "ask";
/// Tickets for AI agents start with this word, and their words are joined by `;`, not `,`:
/// hosts from before agents read the whole text as one unknown word, so there the ticket
/// allows nothing and is refused, instead of letting the agent in as its user.
const TICKET_AGENT: &str = "agent";

/// What a ticket's text says ([`Perms::read_ticket`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TicketRole {
    pub perms: Perms,
    /// Ask the person at the computer first.
    pub ask: bool,
    /// An AI agent, not the user in person.
    pub agent: Option<AgentMark>,
}

impl Perms {
    pub const NONE: Perms = Perms(0);
    pub const ALL: Perms = Perms((1 << Perm::ALL.len()) - 1);

    pub const fn of(list: &[Perm]) -> Perms {
        let mut bits = 0;
        let mut i = 0;
        while i < list.len() {
            bits |= list[i].bit();
            i += 1;
        }
        Perms(bits)
    }

    /// What "view only" always allowed: the screen, and its sound.
    pub const VIEW: Perms = Perms::of(&[Perm::Screen, Perm::Audio]);
    pub const FILES: Perms = Perms::of(&[Perm::Download, Perm::Upload]);
    pub const TERMINAL: Perms = Perms::of(&[Perm::Terminal]);
    /// The most an AI agent ever gets: the screen, keyboard and mouse, files both ways, a
    /// terminal (not as administrator) and tunnels. Never the clipboard, the sound,
    /// restarting, locking, the black screen or blocking the computer's own keyboard: the
    /// last ones would hide what it does from whoever is at the computer.
    pub const AGENT_MAX: Perms =
        Perms::of(&[Perm::Screen, Perm::Input, Perm::Download, Perm::Upload, Perm::Terminal, Perm::Tunnel]);

    pub fn has(self, p: Perm) -> bool {
        self.0 & p.bit() != 0
    }

    pub fn with(self, p: Perm) -> Perms {
        Perms(self.0 | p.bit())
    }

    pub fn without(self, p: Perm) -> Perms {
        Perms(self.0 & !p.bit())
    }

    pub fn set(&mut self, p: Perm, on: bool) {
        *self = if on { self.with(p) } else { self.without(p) };
    }

    pub fn union(self, o: Perms) -> Perms {
        Perms(self.0 | o.0)
    }

    pub fn intersect(self, o: Perms) -> Perms {
        Perms(self.0 & o.0)
    }

    /// Everything `o` allows is allowed here too.
    pub fn covers(self, o: Perms) -> bool {
        o.0 & !self.0 == 0
    }

    pub fn is_none(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Perm> {
        Perm::ALL.into_iter().filter(move |p| self.has(*p))
    }

    /// `"screen,input,clipboard"`.
    pub fn to_text(self) -> String {
        self.iter().map(Perm::word).collect::<Vec<_>>().join(",")
    }

    /// Reads [`Perms::to_text`]; unknown words are skipped. `"files"` (the coarse word) means
    /// both directions.
    pub fn parse(s: &str) -> Perms {
        let mut p = Perms::NONE;
        for w in s.split(',').map(str::trim) {
            if w == "files" {
                p = p.union(Perms::FILES);
            } else if let Some(one) = Perm::from_word(w) {
                p = p.with(one);
            }
        }
        p
    }

    /// The coarse view: what [`Access`] can say of it.
    pub fn access(self) -> Access {
        Access {
            screen: self.has(Perm::Screen),
            input: self.has(Perm::Input),
            files: self.has(Perm::Download) || self.has(Perm::Upload),
            terminal: self.has(Perm::Terminal),
        }
    }

    /// What hosts before [`Perms`] let a session with this access do: full control is
    /// everything; otherwise the screen comes with its sound, the keyboard and mouse with
    /// the clipboard, files both ways.
    pub fn from_access(a: Access) -> Perms {
        if a.screen && a.input && a.files {
            return Perms::ALL;
        }
        let mut p = Perms::NONE;
        if a.screen {
            p = p.union(Perms::VIEW);
        }
        if a.input {
            p = p.with(Perm::Input).with(Perm::Clipboard);
        }
        if a.files {
            p = p.union(Perms::FILES);
        }
        if a.terminal {
            p = p.with(Perm::Terminal);
        }
        p
    }

    /// The most of `self` a host before [`Perms`] can be trusted with: the access to put in
    /// its ticket, such that what it then allows ([`Perms::from_access`]) never exceeds
    /// `self`. Full control only when `self` is everything.
    pub fn legacy(self) -> Access {
        if self == Perms::ALL {
            return Access::FULL;
        }
        let mut a = Access {
            screen: self.covers(Perms::VIEW),
            input: self.has(Perm::Input) && self.has(Perm::Clipboard),
            files: self.covers(Perms::FILES),
            terminal: self.has(Perm::Terminal),
        };
        // All three would mean full control there.
        if a.screen && a.input && a.files {
            a.files = false;
        }
        a
    }

    /// The ticket's text for a host that knows [`Perms`].
    pub fn ticket_text(self, ask: bool) -> String {
        let mut words = vec![TICKET_V2.to_string()];
        words.extend(self.iter().map(|p| p.word().to_string()));
        if ask {
            words.push(TICKET_ASK.to_string());
        }
        words.join(",")
    }

    /// Reads a ticket's text: what it allows, and whether the person at the computer must
    /// be asked first. Tickets from older servers (no `v2`) mean what they meant before.
    pub fn from_ticket(text: &str) -> (Perms, bool) {
        let words: Vec<&str> = text.split(',').map(str::trim).collect();
        if words.first() == Some(&TICKET_V2) {
            (Perms::parse(text), words.contains(&TICKET_ASK))
        } else {
            (Perms::from_access(Access::from_text(text)), false)
        }
    }

    /// The ticket's text for an AI agent (see [`TICKET_AGENT`]); only what [`Perms::AGENT_MAX`]
    /// allows of `self` goes in.
    pub fn agent_ticket_text(self, ask: bool, agent: &AgentMark) -> String {
        let name: String = agent.name.bytes().map(|b| format!("{b:02x}")).collect();
        let mut words = vec![TICKET_AGENT.to_string(), format!("id={}", agent.id), format!("name={name}")];
        words.extend(self.intersect(Perms::AGENT_MAX).iter().map(|p| p.word().to_string()));
        if ask {
            words.push(TICKET_ASK.to_string());
        }
        words.join(";")
    }

    /// Reads a ticket's text, for a person ([`Perms::from_ticket`]) or an AI agent.
    pub fn read_ticket(text: &str) -> TicketRole {
        let Some(rest) = text.strip_prefix(TICKET_AGENT).and_then(|r| r.strip_prefix(';')) else {
            let (perms, ask) = Perms::from_ticket(text);
            return TicketRole { perms, ask, agent: None };
        };
        let (mut perms, mut ask, mut id, mut name) = (Perms::NONE, false, None, String::new());
        for w in rest.split(';').map(str::trim) {
            if let Some(v) = w.strip_prefix("id=") {
                id = v.parse::<i64>().ok().filter(|i| *i > 0);
            } else if let Some(v) = w.strip_prefix("name=") {
                let bytes: Option<Vec<u8>> = (0..v.len())
                    .step_by(2)
                    .map(|i| v.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
                    .collect();
                name = bytes.and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
            } else if w == TICKET_ASK {
                ask = true;
            } else if let Some(p) = Perm::from_word(w) {
                perms = perms.with(p);
            }
        }
        match id {
            Some(id) => {
                TicketRole { perms: perms.intersect(Perms::AGENT_MAX), ask, agent: Some(AgentMark { id, name }) }
            }
            // An agent's ticket that does not say which one allows nothing.
            None => TicketRole { perms: Perms::NONE, ask, agent: None },
        }
    }

    /// "full control", "view only", or the list ("see the screen, sound").
    pub fn label(self) -> String {
        match self {
            Perms::ALL => "full control".into(),
            Perms::NONE => "no access".into(),
            p => p.iter().map(Perm::label).collect::<Vec<_>>().join(", "),
        }
    }
}

impl Serialize for Perms {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_text())
    }
}

impl<'de> Deserialize<'de> for Perms {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(Perms::parse(&s))
    }
}

/// One thing a member may do in a group, besides using the computers shared with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupPerm {
    /// Add people to the group.
    AddMembers,
    /// Take people out of it.
    RemoveMembers,
    /// Change what other members may do in it (never beyond what one may do oneself).
    Roles,
    /// Share with the group computers one manages, and change what the group may do there.
    AddMachines,
    /// Take computers out of the group.
    RemoveMachines,
    /// Rename the group.
    Rename,
    /// Delete the group.
    Delete,
}

impl GroupPerm {
    pub const ALL: [GroupPerm; 7] = [
        GroupPerm::AddMembers,
        GroupPerm::RemoveMembers,
        GroupPerm::Roles,
        GroupPerm::AddMachines,
        GroupPerm::RemoveMachines,
        GroupPerm::Rename,
        GroupPerm::Delete,
    ];

    const fn bit(self) -> u8 {
        1 << self as u8
    }

    pub fn word(self) -> &'static str {
        match self {
            GroupPerm::AddMembers => "add-members",
            GroupPerm::RemoveMembers => "remove-members",
            GroupPerm::Roles => "roles",
            GroupPerm::AddMachines => "add-machines",
            GroupPerm::RemoveMachines => "remove-machines",
            GroupPerm::Rename => "rename",
            GroupPerm::Delete => "delete",
        }
    }

    pub fn from_word(w: &str) -> Option<GroupPerm> {
        GroupPerm::ALL.into_iter().find(|p| p.word() == w)
    }
}

/// A set of [`GroupPerm`]s. All of them make a group admin; none, a plain member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GroupPerms(u8);

impl GroupPerms {
    pub const NONE: GroupPerms = GroupPerms(0);
    pub const ALL: GroupPerms = GroupPerms((1 << GroupPerm::ALL.len()) - 1);

    pub const fn of(list: &[GroupPerm]) -> GroupPerms {
        let mut bits = 0;
        let mut i = 0;
        while i < list.len() {
            bits |= list[i].bit();
            i += 1;
        }
        GroupPerms(bits)
    }

    /// Looks after the people: adds and removes them.
    pub const PEOPLE: GroupPerms = GroupPerms::of(&[GroupPerm::AddMembers, GroupPerm::RemoveMembers]);
    /// Looks after the computers: adds and removes them.
    pub const COMPUTERS: GroupPerms = GroupPerms::of(&[GroupPerm::AddMachines, GroupPerm::RemoveMachines]);

    pub fn has(self, p: GroupPerm) -> bool {
        self.0 & p.bit() != 0
    }

    pub fn with(self, p: GroupPerm) -> GroupPerms {
        GroupPerms(self.0 | p.bit())
    }

    pub fn set(&mut self, p: GroupPerm, on: bool) {
        *self = if on { self.with(p) } else { GroupPerms(self.0 & !p.bit()) };
    }

    pub fn union(self, o: GroupPerms) -> GroupPerms {
        GroupPerms(self.0 | o.0)
    }

    pub fn covers(self, o: GroupPerms) -> bool {
        o.0 & !self.0 == 0
    }

    pub fn is_admin(self) -> bool {
        self == GroupPerms::ALL
    }

    pub fn iter(self) -> impl Iterator<Item = GroupPerm> {
        GroupPerm::ALL.into_iter().filter(move |p| self.has(*p))
    }

    /// How a member's row stores it: `"admin"`, `"member"`, or the words.
    pub fn to_text(self) -> String {
        match self {
            GroupPerms::ALL => "admin".into(),
            GroupPerms::NONE => "member".into(),
            p => p.iter().map(GroupPerm::word).collect::<Vec<_>>().join(","),
        }
    }

    pub fn parse(s: &str) -> GroupPerms {
        match s.trim() {
            "admin" => GroupPerms::ALL,
            "member" | "" => GroupPerms::NONE,
            s => s.split(',').filter_map(|w| GroupPerm::from_word(w.trim())).fold(GroupPerms::NONE, GroupPerms::with),
        }
    }
}

impl Serialize for GroupPerms {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_text())
    }
}

impl<'de> Deserialize<'de> for GroupPerms {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(GroupPerms::parse(&s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips() {
        for p in [Perms::ALL, Perms::NONE, Perms::VIEW, Perms::of(&[Perm::Input, Perm::Tunnel])] {
            assert_eq!(Perms::parse(&p.to_text()), p);
        }
        assert_eq!(Perms::parse("files,whatever,screen"), Perms::FILES.with(Perm::Screen));
        for g in [GroupPerms::ALL, GroupPerms::NONE, GroupPerms::PEOPLE, GroupPerms::COMPUTERS] {
            assert_eq!(GroupPerms::parse(&g.to_text()), g);
        }
        assert_eq!(GroupPerms::ALL.to_text(), "admin");
        let json = serde_json::to_string(&Perms::VIEW).unwrap();
        assert_eq!(json, "\"screen,audio\"");
        assert_eq!(serde_json::from_str::<Perms>(&json).unwrap(), Perms::VIEW);
    }

    #[test]
    fn tickets_old_and_new() {
        // Older servers' tickets mean what they meant to older hosts.
        assert_eq!(Perms::from_ticket("screen,input,files"), (Perms::ALL, false));
        assert_eq!(Perms::from_ticket("control"), (Perms::ALL, false));
        assert_eq!(Perms::from_ticket("screen"), (Perms::VIEW, false));
        assert_eq!(Perms::from_ticket("files"), (Perms::FILES, false));
        // Newer ones say exactly what they allow.
        let p = Perms::of(&[Perm::Screen, Perm::Input]);
        assert_eq!(Perms::from_ticket(&p.ticket_text(false)), (p, false));
        assert_eq!(Perms::from_ticket(&p.ticket_text(true)), (p, true));
        // An older host reading a newer ticket sees no files, so never full control.
        assert!(!Access::from_text(&Perms::ALL.ticket_text(false)).files);
    }

    #[test]
    fn agent_tickets() {
        let agent = AgentMark { id: 7, name: "CI, tests; já".into() };
        let text = Perms::ALL.agent_ticket_text(true, &agent);
        let role = Perms::read_ticket(&text);
        assert_eq!(role, TicketRole { perms: Perms::AGENT_MAX, ask: true, agent: Some(agent.clone()) });
        assert!(!role.perms.has(Perm::Privacy) && !role.perms.has(Perm::AdminTerminal));
        // Hosts from before agents see a ticket that allows nothing (and refuse it).
        assert_eq!(Perms::from_ticket(&text), (Perms::NONE, false));
        assert_eq!(Access::from_text(&text), Access::NONE);
        // People's tickets read as before.
        let p = Perms::of(&[Perm::Screen, Perm::Input]);
        assert_eq!(Perms::read_ticket(&p.ticket_text(true)), TicketRole { perms: p, ask: true, agent: None });
        // No id: nothing.
        assert!(Perms::read_ticket("agent;terminal").perms.is_none());
    }

    #[test]
    fn older_hosts_never_get_more() {
        let all_subsets = (0..=Perms::ALL.0).map(Perms);
        for p in all_subsets {
            let given = Perms::from_access(p.legacy());
            assert!(p.covers(given), "{p:?} would give {given:?}");
        }
        assert_eq!(Perms::ALL.legacy(), Access::FULL);
        assert_eq!(Perms::VIEW.legacy(), Access::VIEW);
        assert_eq!(Perms::FILES.legacy(), Access::FILES);
        assert_eq!(Perms::TERMINAL.legacy(), Access::TERMINAL);
        assert_eq!(Perms::from_access(Access::VIEW), Perms::VIEW);
    }
}
