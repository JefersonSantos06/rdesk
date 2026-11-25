//! No wallpaper while a session sees the screen (`hide_wallpaper` in host.toml): a photo
//! costs far more to send than a plain color. A helper started as the signed-in person
//! (`rdesk host file-helper wallpaper`) takes it away and puts it back when its standard
//! input closes: when the session ends, and also when the host stops or crashes. Nothing is
//! written to the person's settings, so even a helper that dies leaves the wallpaper to come
//! back at their next sign-in.

/// Hides the wallpaper until dropped.
pub struct Hidden {
    #[cfg(windows)]
    helper: Option<windows::Helper>,
}

impl Hidden {
    /// Take the wallpaper away for as long as this lives (Windows; elsewhere nothing).
    pub fn start() -> Self {
        #[cfg(windows)]
        {
            let helper = match windows::Helper::start() {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("wallpaper: {e:#}");
                    None
                }
            };
            Self { helper }
        }
        #[cfg(not(windows))]
        {
            Self {}
        }
    }
}

impl Drop for Hidden {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(h) = self.helper.take() {
            h.stop();
        }
    }
}

/// The helper's side: take the wallpaper away, wait until standard input closes, put it back.
#[cfg(windows)]
pub fn hold() -> anyhow::Result<()> {
    windows::hold()
}

#[cfg(windows)]
mod windows {
    use std::time::Duration;

    use anyhow::{Context, Result, bail};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SPI_GETDESKWALLPAPER, SPI_SETDESKWALLPAPER, SPIF_SENDCHANGE, SystemParametersInfoW,
    };

    use crate::win::proc::{self, Env};

    enum Child {
        /// Started by the service's host (as SYSTEM) with the signed-in person's token.
        AsUser(proc::Spawned),
        /// Started by a host that already runs as that person.
        Plain(std::process::Child),
    }

    pub struct Helper(Child);

    impl Helper {
        /// `None`: nobody is signed in (the sign-in screen has no wallpaper of theirs).
        pub fn start() -> Result<Option<Self>> {
            let exe = std::env::current_exe().context("finding rdesk.exe")?;
            // Only rdesk itself has the helper (not, say, a test program hosting a session).
            let name = exe.file_stem().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if !(name == "rdesk" || name.starts_with("rdesk@") || name.starts_with("rdesk-host")) {
                bail!("{} has no wallpaper helper", exe.display());
            }
            if proc::is_system() {
                let Some(session) = proc::console_session() else { return Ok(None) };
                let Ok(token) = proc::user_token(session) else { return Ok(None) };
                let sp = proc::spawn(&token, &exe, &["host", "file-helper", "wallpaper"], Env::OfUser, true, false)?;
                return Ok(Some(Self(Child::AsUser(sp))));
            }
            use std::os::windows::process::CommandExt;
            let child = std::process::Command::new(exe)
                .args(["host", "file-helper", "wallpaper"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
                .spawn()?;
            Ok(Some(Self(Child::Plain(child))))
        }

        /// Close its input (it puts the wallpaper back and exits); wait for it elsewhere.
        pub fn stop(self) {
            std::thread::spawn(move || match self.0 {
                Child::AsUser(mut sp) => {
                    drop(sp.stdin.take());
                    if sp.child.wait_timeout(Duration::from_secs(10)).is_none() {
                        sp.child.kill();
                    }
                }
                Child::Plain(mut c) => {
                    drop(c.stdin.take());
                    let _ = c.wait();
                }
            });
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn current() -> String {
        let mut buf = [0u16; 1024];
        let ok = unsafe { SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, buf.as_mut_ptr().cast(), 0) };
        if ok == 0 {
            return String::new();
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// What the person chose (`HKCU\Control Panel\Desktop\Wallpaper`): never changed here.
    fn chosen() -> String {
        use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
        let (key, name) = (wide(r"Control Panel\Desktop"), wide("Wallpaper"));
        let mut buf = [0u16; 1024];
        let mut size = (buf.len() * 2) as u32;
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if r != 0 {
            return String::new();
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    /// Show `path` ("" for none) without saving it to the person's settings.
    fn set(path: &str) -> Result<()> {
        let mut p = wide(path);
        if unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, p.as_mut_ptr().cast(), SPIF_SENDCHANGE) } == 0 {
            bail!("SystemParametersInfo: {}", std::io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn hold() -> Result<()> {
        // A helper that died earlier may have left none showing: then the chosen one comes back.
        let mut original = current();
        if original.is_empty() {
            original = chosen();
        }
        let hidden = !original.is_empty() && set("").is_ok();
        // Until the host closes our input (or goes away).
        let mut sink = [0u8; 64];
        while matches!(std::io::Read::read(&mut std::io::stdin(), &mut sink), Ok(n) if n > 0) {}
        if hidden {
            set(&original)?;
        }
        Ok(())
    }
}
