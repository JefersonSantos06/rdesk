//! Locking the computer: its sign-in screen comes up, as with Win+L. A session asks for it
//! now ([`rdesk_proto::ExtClient::Lock`]) or for when it ends
//! ([`rdesk_proto::ExtClient::LockOnEnd`], and `lock_on_end` in host.toml).

use anyhow::Result;

/// This computer can be locked from here.
pub fn supported() -> bool {
    cfg!(desktop)
}

/// Lock the computer. Nothing to do when it is already locked or nobody is signed in.
pub fn lock() -> Result<()> {
    #[cfg(windows)]
    {
        windows::lock()
    }
    #[cfg(target_os = "macos")]
    {
        mac::lock()
    }
    #[cfg(all(desktop, target_os = "linux"))]
    {
        linux::lock()
    }
    #[cfg(not(any(windows, target_os = "macos", all(desktop, target_os = "linux"))))]
    {
        anyhow::bail!("this computer cannot be locked from rdesk")
    }
}

/// Lock it from this process, which runs as the signed-in person (the service's helper,
/// `rdesk host file-helper lock`).
#[cfg(windows)]
pub fn lock_here() -> Result<()> {
    use windows_sys::Win32::System::Shutdown::LockWorkStation;
    if unsafe { LockWorkStation() } == 0 {
        anyhow::bail!("LockWorkStation: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use anyhow::{Context, Result, bail};

    use crate::win::proc::{self, Env};

    pub fn lock() -> Result<()> {
        // The sign-in screen, the lock screen or a UAC prompt has the keyboard: locked already
        // (or nobody signed in), or about to be.
        if crate::win::desktop::input_desktop_name().is_some_and(|d| d.eq_ignore_ascii_case("winlogon")) {
            return Ok(());
        }
        if !proc::is_system() {
            return super::lock_here();
        }
        // Run by the service as SYSTEM: Windows locks a session for whoever is signed in to
        // it, so ask a helper started as that person.
        let Some(session) = proc::console_session() else { return Ok(()) };
        let token = match proc::user_token(session) {
            Ok(t) => t,
            // Nobody signed in: the sign-in screen is up already.
            Err(_) => return Ok(()),
        };
        let exe = std::env::current_exe().context("finding rdesk.exe")?;
        let sp = proc::spawn(&token, &exe, &["host", "file-helper", "lock"], Env::OfUser, false, false)?;
        match sp.child.wait_timeout(Duration::from_secs(10)) {
            Some(0) => Ok(()),
            Some(code) => bail!("the lock helper failed (exit code {code})"),
            None => {
                sp.child.kill();
                bail!("the lock helper did not answer")
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_int, c_void};

    use anyhow::{Result, bail};

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    /// What the menu bar's "Lock Screen" calls (no permission prompt, no keystrokes).
    pub fn lock() -> Result<()> {
        unsafe {
            let lib = dlopen(c"/System/Library/PrivateFrameworks/login.framework/Versions/Current/login".as_ptr(), 1);
            if lib.is_null() {
                bail!("the system's login framework is missing");
            }
            let f = dlsym(lib, c"SACLockScreenImmediate".as_ptr());
            if f.is_null() {
                bail!("this macOS has no way to lock the screen from rdesk");
            }
            let f: extern "C" fn() -> c_int = std::mem::transmute(f);
            f();
        }
        Ok(())
    }
}

#[cfg(all(desktop, target_os = "linux"))]
mod linux {
    use anyhow::{Result, bail};

    /// The session's own lock (systemd-logind asks its screen locker), else the desktop's.
    pub fn lock() -> Result<()> {
        let tries: [&[&str]; 4] = [
            &["loginctl", "lock-session"],
            &["xdg-screensaver", "lock"],
            &["dm-tool", "lock"],
            &["loginctl", "lock-sessions"],
        ];
        for t in tries {
            let ok = std::process::Command::new(t[0])
                .args(&t[1..])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if ok {
                return Ok(());
            }
        }
        bail!("no screen locker answered (loginctl, xdg-screensaver)")
    }
}
