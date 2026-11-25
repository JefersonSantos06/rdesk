//! The app's two languages, English and Brazilian Portuguese.
//!
//! Every text shown to people carries both versions where it is written:
//!
//! ```
//! use rdesk_common::{t, tf};
//! let name = "PC da sala";
//! let label: &str = t!("Connect", "Conectar");
//! let toast: String = tf!("Opening {name}…", "Abrindo {name}…");
//! ```
//!
//! The language is one setting for the whole process ([`set`]), chosen in Settings or taken
//! from the system ([`resolve`]). Before anything sets it, it is English: the command line
//! and the server stay in English. Only what people read is translated, never what goes to
//! the server, to logs or over the wire.

use std::sync::atomic::{AtomicBool, Ordering};

use rdesk_proto::api::{ShareRole, Visibility};
use rdesk_proto::{Access, GroupPerm, GroupPerms, Perm, Perms};
use serde::{Deserialize, Serialize};

/// A language the app speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Pt,
}

/// The language chosen in Settings (`language` in client.toml).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LanguagePref {
    /// The system's language (Portuguese if it is Portuguese, English otherwise).
    #[default]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "pt-br")]
    Portuguese,
}

static PORTUGUESE: AtomicBool = AtomicBool::new(false);

/// Tests that read or change the language hold this (it is one setting for the process).
#[cfg(test)]
pub(crate) static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Speak `lang` from now on (the whole process).
pub fn set(lang: Lang) {
    PORTUGUESE.store(lang == Lang::Pt, Ordering::Relaxed);
}

pub fn lang() -> Lang {
    if is_pt() { Lang::Pt } else { Lang::En }
}

pub fn is_pt() -> bool {
    PORTUGUESE.load(Ordering::Relaxed)
}

/// The text in the current language (what [`t!`](crate::t) expands to).
pub fn pick(en: &'static str, pt: &'static str) -> &'static str {
    if is_pt() { pt } else { en }
}

/// The language a preference means here.
pub fn resolve(pref: LanguagePref) -> Lang {
    match pref {
        LanguagePref::English => Lang::En,
        LanguagePref::Portuguese => Lang::Pt,
        LanguagePref::System => system(),
    }
}

/// Set the language from client.toml (or the system's).
pub fn init_from_config() {
    let pref = crate::config::load_toml::<crate::config::ClientConfig>(crate::config::CLIENT_CONFIG)
        .map(|c| c.app.language)
        .unwrap_or_default();
    set(resolve(pref));
}

/// Portuguese if the system's language is, English otherwise.
pub fn system() -> Lang {
    match system_locale() {
        Some(l) if is_portuguese(&l) => Lang::Pt,
        _ => Lang::En,
    }
}

fn is_portuguese(locale: &str) -> bool {
    let l = locale.trim().to_ascii_lowercase();
    l == "pt" || l.starts_with("pt-") || l.starts_with("pt_") || l.starts_with("pt.")
}

/// The user's locale ("pt-BR", "en_US.UTF-8"…), if it can be found.
fn system_locale() -> Option<String> {
    // Set explicitly (also how a terminal session says it).
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(var)
            && !v.is_empty()
            && v != "C"
            && v != "POSIX"
        {
            return Some(v);
        }
    }
    platform_locale()
}

#[cfg(windows)]
fn platform_locale() -> Option<String> {
    // The display language the user chose (not the regional format).
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // Primary language id: the low 10 bits; LANG_PORTUGUESE = 0x16.
    let id = unsafe { GetUserDefaultUILanguage() } & 0x3ff;
    Some(if id == 0x16 { "pt".into() } else { "en".into() })
}

#[cfg(target_os = "macos")]
fn platform_locale() -> Option<String> {
    // Apps opened from the Finder have no LANG: ask for the first preferred language.
    let out = std::process::Command::new("defaults").args(["read", "-g", "AppleLanguages"]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    text.split('"').nth(1).map(str::to_string)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn platform_locale() -> Option<String> {
    None
}

/// The text for one of `t!`'s two versions.
#[macro_export]
macro_rules! t {
    ($en:literal, $pt:literal $(,)?) => {
        $crate::i18n::pick($en, $pt)
    };
}

/// Like `format!`, with the English and the Portuguese format strings (arguments in both
/// may be captured names, `{name}`, or positional, given after them).
#[macro_export]
macro_rules! tf {
    ($en:literal, $pt:literal $(, $($arg:tt)*)?) => {
        if $crate::i18n::is_pt() {
            format!($pt $(, $($arg)*)?)
        } else {
            format!($en $(, $($arg)*)?)
        }
    };
}

/// A share's role, as people read it.
pub fn role_label(r: ShareRole) -> &'static str {
    match r {
        ShareRole::Control => t!("full control", "controle total"),
        ShareRole::View => t!("view only", "só visualizar"),
        ShareRole::Files => t!("files only", "só arquivos"),
        ShareRole::Terminal => t!("terminal only", "só terminal"),
    }
}

/// One permission, as people read it.
pub fn perm_label(p: Perm) -> &'static str {
    match p {
        Perm::Screen => t!("see the screen", "ver a tela"),
        Perm::Input => t!("keyboard and mouse", "teclado e mouse"),
        Perm::Clipboard => t!("clipboard", "área de transferência"),
        Perm::Download => t!("copy files from it", "copiar arquivos dele"),
        Perm::Upload => t!("send files to it", "enviar arquivos para ele"),
        Perm::Terminal => t!("terminal", "terminal"),
        Perm::AdminTerminal => t!("terminal as administrator", "terminal como administrador"),
        Perm::Tunnel => t!("port tunnels", "túneis de portas"),
        Perm::Audio => t!("sound", "som"),
        Perm::Power => t!("restart it", "reiniciar"),
        Perm::Lock => t!("lock it", "bloquear"),
        Perm::Privacy => t!("black screen and blocking its keyboard", "tela preta e bloquear o teclado dele"),
    }
}

/// What a session may do, in detail, as people read it: "full control", "view only"… or
/// the list.
pub fn perms_label(p: Perms) -> String {
    for r in ShareRole::ALL {
        if r.perms() == p {
            return role_label(r).into();
        }
    }
    if p.is_none() {
        return t!("no access", "sem acesso").into();
    }
    p.iter().map(perm_label).collect::<Vec<_>>().join(", ")
}

/// The permissions themselves, listed ("everything" for all of them): for a profile shown
/// under its name.
pub fn perms_list(p: Perms) -> String {
    match p {
        Perms::ALL => t!("everything", "tudo").into(),
        Perms::NONE => t!("nothing", "nada").into(),
        p => p.iter().map(perm_label).collect::<Vec<_>>().join(", "),
    }
}

/// An access profile's name: the built-in ones in the reader's language.
pub fn profile_name(p: &rdesk_proto::api::Profile) -> String {
    match p.builtin {
        Some(r) => {
            let l = role_label(r);
            let mut c = l.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
        None => p.name.clone(),
    }
}

/// One thing a member may do in a group, as people read it.
pub fn group_perm_label(p: GroupPerm) -> &'static str {
    match p {
        GroupPerm::AddMembers => t!("add people", "adicionar pessoas"),
        GroupPerm::RemoveMembers => t!("remove people", "remover pessoas"),
        GroupPerm::Roles => t!("change what members may do", "mudar o que os membros podem fazer"),
        GroupPerm::AddMachines => t!("add computers", "adicionar computadores"),
        GroupPerm::RemoveMachines => t!("remove computers", "remover computadores"),
        GroupPerm::Rename => t!("rename the group", "renomear o grupo"),
        GroupPerm::Delete => t!("delete the group", "excluir o grupo"),
    }
}

/// A member's group permissions in a word or two: "admin", "member", "looks after people"…
pub fn group_perms_label(p: GroupPerms) -> String {
    match p {
        GroupPerms::ALL => t!("admin", "administrador").into(),
        GroupPerms::NONE => t!("member", "membro").into(),
        GroupPerms::PEOPLE => t!("manages people", "gerencia pessoas").into(),
        GroupPerms::COMPUTERS => t!("manages computers", "gerencia computadores").into(),
        p => p.iter().map(group_perm_label).collect::<Vec<_>>().join(", "),
    }
}

/// When a share ends, from `now`: "ends in 3 h", "ends in 5 days", "ended".
pub fn ends_label(until: i64, now: i64) -> String {
    let left = until - now;
    if left <= 0 {
        return t!("ended", "terminou").into();
    }
    let span = if left < 3600 {
        format!("{} min", (left + 59) / 60)
    } else if left < 48 * 3600 {
        format!("{} h", (left + 3599) / 3600)
    } else if is_pt() {
        format!("{} dias", (left + 86_399) / 86_400)
    } else {
        format!("{} days", (left + 86_399) / 86_400)
    };
    tf!("ends in {span}", "termina em {span}")
}

/// The days of the week, Monday first (short).
pub fn weekdays() -> [&'static str; 7] {
    if is_pt() {
        ["seg", "ter", "qua", "qui", "sex", "sáb", "dom"]
    } else {
        ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
    }
}

/// "Mon–Fri 08:00–18:00 (UTC-03:00)".
pub fn hours_label(h: &rdesk_proto::api::Hours) -> String {
    let names = weekdays();
    let on: Vec<usize> = (0..7).filter(|d| h.days & (1 << d) != 0).collect();
    // Runs of days: "seg–sex, dom".
    let mut parts = Vec::new();
    let mut i = 0;
    while i < on.len() {
        let mut j = i;
        while j + 1 < on.len() && on[j + 1] == on[j] + 1 {
            j += 1;
        }
        parts.push(match j - i {
            0 => names[on[i]].to_string(),
            1 => format!("{}, {}", names[on[i]], names[on[j]]),
            _ => format!("{}–{}", names[on[i]], names[on[j]]),
        });
        i = j + 1;
    }
    let hm = |m: u16| format!("{:02}:{:02}", m / 60, m % 60);
    let times =
        if h.from == h.to { t!("all day", "o dia todo").to_string() } else { format!("{}–{}", hm(h.from), hm(h.to)) };
    let off = h.utc_offset;
    let sign = if off < 0 { '-' } else { '+' };
    format!("{} {times} (UTC{sign}{:02}:{:02})", parts.join(", "), off.unsigned_abs() / 60, off.unsigned_abs() % 60)
}

/// What a session may do, as people read it.
pub fn access_label(a: Access) -> String {
    if !is_pt() {
        return a.label();
    }
    match a {
        Access::FULL => "controle total".into(),
        Access::VIEW => "só visualizar".into(),
        Access::FILES => "só arquivos".into(),
        Access::TERMINAL => "só terminal".into(),
        Access::NONE => "sem acesso".into(),
        a => {
            let mut parts = Vec::new();
            if a.screen {
                parts.push("tela");
            }
            if a.input {
                parts.push("controle");
            }
            if a.files {
                parts.push("arquivos");
            }
            if a.terminal {
                parts.push("terminal");
            }
            parts.join(" + ")
        }
    }
}

/// Who may see a computer, as people read it.
pub fn visibility_label(v: Visibility) -> &'static str {
    match v {
        Visibility::Private => t!("only me", "só eu"),
        Visibility::Shared => t!("shared", "compartilhado"),
        Visibility::Everyone => t!("everyone", "todos"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales() {
        for l in ["pt", "pt-BR", "pt_BR.UTF-8", "PT-br", "pt-PT"] {
            assert!(is_portuguese(l), "{l}");
        }
        for l in ["en", "en-US", "es_ES", "C", "ptx", ""] {
            assert!(!is_portuguese(l), "{l}");
        }
    }

    #[test]
    fn macros_and_language() {
        let _lang = TEST_LOCK.lock().unwrap();
        let name = "PC";
        set(Lang::En);
        assert_eq!(t!("Connect", "Conectar"), "Connect");
        assert_eq!(tf!("Opening {name}…", "Abrindo {name}…"), "Opening PC…");
        assert_eq!(tf!("{} of {}", "{} de {}", 1, 2), "1 of 2");
        assert_eq!(role_label(ShareRole::View), "view only");
        set(Lang::Pt);
        assert_eq!(t!("Connect", "Conectar"), "Conectar");
        assert_eq!(tf!("Opening {name}…", "Abrindo {name}…"), "Abrindo PC…");
        assert_eq!(tf!("{} of {}", "{} de {}", 1, 2), "1 de 2");
        assert_eq!(access_label(Access::FULL), "controle total");
        set(Lang::En);
    }

    #[test]
    fn preference_in_toml() {
        #[derive(Serialize, Deserialize)]
        struct S {
            language: LanguagePref,
        }
        let s: S = toml::from_str("language = \"pt-br\"").unwrap();
        assert_eq!(s.language, LanguagePref::Portuguese);
        let s: S = toml::from_str("language = \"system\"").unwrap();
        assert_eq!(s.language, LanguagePref::System);
        assert_eq!(toml::to_string(&S { language: LanguagePref::English }).unwrap().trim(), "language = \"en\"");
    }
}
