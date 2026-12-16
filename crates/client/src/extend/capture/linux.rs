//! Linux: X11 or Wayland, by the session. Under XWayland a `DISPLAY` exists but shows only X
//! programs' input, so a Wayland session never takes the X11 path.

use anyhow::Result;

use super::decode::wayland_session;
use super::{Capture, ScreenRect};

fn wayland() -> bool {
    let var = |k| std::env::var(k).ok();
    wayland_session(
        var("RDESK_WAYLAND").as_deref(),
        var("XDG_SESSION_TYPE").as_deref(),
        var("WAYLAND_DISPLAY").as_deref(),
    )
}

pub fn screens() -> Vec<ScreenRect> {
    if wayland() { super::wayland::screens() } else { super::x11::screens() }
}

/// Nothing for the person to allow beforehand: the Wayland portal asks when the group starts.
pub fn ready() -> Result<()> {
    Ok(())
}

pub fn open() -> Result<Box<dyn Capture>> {
    if wayland() { super::wayland::open() } else { super::x11::open() }
}
