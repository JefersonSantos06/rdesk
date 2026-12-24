//! Shared rdesk logic used by both host and client.

pub mod account;
pub mod agent;
pub mod auth;
pub mod clipboard;
pub mod config;
pub mod directory;
pub mod files;
#[cfg(feature = "h264")]
pub mod h264;
#[cfg(target_os = "android")]
pub mod h264_android;
pub mod i18n;
pub mod release;
pub mod ticket;
pub mod tiles;
pub mod transport;
pub mod uplink;

pub use rdesk_proto as proto;

/// What rdesk's host marks the input it types with, where the system lets it (a Mac event's
/// source user data), so this computer's own capture never takes it for a touch.
pub const INJECTED_MARK: i64 = 0x7264_6573; // "rdes"

/// Microseconds since an arbitrary process-wide epoch (for RTT pings).
pub fn now_us() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

static DEVICE_NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Name this device by `name` instead of its host name (a phone's own name, as the user
/// set it; its host name is meaningless there). Set once, at start.
pub fn set_device_name(name: String) {
    let _ = DEVICE_NAME.set(name);
}

pub fn local_hostname() -> String {
    if let Some(n) = DEVICE_NAME.get() {
        return n.clone();
    }
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// A command for a helper CLI (`tailscale`, `op`). On Windows it gets no console window of
/// its own, which would otherwise flash up whenever the GUI launcher (detached from any
/// console) runs one.
pub fn command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = tokio::process::Command::new(program);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// [`command`] for code that does not run on tokio. Windows: needed for every console program
/// started from the app, the service or the helpers they run, which have no console window
/// for it to share (Windows would open a new one).
pub fn std_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}
