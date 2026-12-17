//! The host's control pipe, for when the Windows service runs the host: the desktop app
//! asks it for its status, ends the session, or restarts it after a settings change
//! (administrators only). One JSON request line, one JSON response line.

use std::time::Duration;

use anyhow::{Result, anyhow};
use rdesk_common::t;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::control::{Ctl, HostState, HostStatus, Reporter};

pub const PIPE: &str = r"\\.\pipe\rdesk-host";

/// The control pipe: [`PIPE`], one per computer, unless `RDESK_HOST_PIPE` names another (tests,
/// which must not meet the installed service's host).
pub fn pipe_name() -> String {
    std::env::var("RDESK_HOST_PIPE").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| PIPE.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub enum Request {
    Status,
    /// End the current session (anyone at the computer may).
    Disconnect,
    /// Stop; the service starts the host again with the new settings. Administrators only.
    Restart,
    /// A presence proof for `user_id` (the host key is for administrators only): anyone at
    /// the computer gets one to see it, administrators one to manage it.
    Here {
        user_id: i64,
        scope: rdesk_proto::api::Here,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Response {
    Status(Box<HostStatus>),
    Ok,
    Error(String),
    /// The presence proof, as the header value.
    Here(String),
}

/// A presence proof from the host the service runs.
pub async fn here(user_id: i64, scope: rdesk_proto::api::Here) -> Result<String> {
    match request(&Request::Here { user_id, scope }).await? {
        Response::Here(p) => Ok(p),
        Response::Error(e) => Err(anyhow!(e)),
        _ => Err(anyhow!(t!("unexpected answer from the host", "resposta inesperada do host"))),
    }
}

/// Ask the host run by the service.
pub async fn request(req: &Request) -> Result<Response> {
    request_at(&pipe_name(), req).await
}

/// Ask the host listening on `pipe`.
pub async fn request_at(pipe: &str, req: &Request) -> Result<Response> {
    #[cfg(windows)]
    {
        imp::request(pipe, req).await
    }
    #[cfg(not(windows))]
    {
        let _ = (pipe, req);
        Err(anyhow!(t!("the rdesk service exists only on Windows", "o serviço do rdesk só existe no Windows")))
    }
}

async fn expect_ok(req: Request) -> Result<()> {
    match request(&req).await? {
        Response::Ok => Ok(()),
        Response::Error(e) => Err(anyhow!(e)),
        _ => Err(anyhow!(t!("unexpected answer from the host", "resposta inesperada do host"))),
    }
}

/// The app's view of the host run by the service: polls its status into `reporter`.
pub struct RemoteHost {
    task: tokio::task::JoinHandle<()>,
    fast: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl RemoteHost {
    pub fn start(rt: &tokio::runtime::Handle, reporter: Reporter) -> Self {
        let fast = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let quick = fast.clone();
        let task = rt.spawn(async move {
            loop {
                let status = match tokio::time::timeout(Duration::from_secs(3), request(&Request::Status)).await {
                    Ok(Ok(Response::Status(s))) => *s,
                    _ => HostStatus {
                        state: HostState::Failed(
                            t!(
                                "The rdesk service is not answering (it may be starting, or stopped).",
                                "O serviço do rdesk não está respondendo (pode estar iniciando ou parado)."
                            )
                            .into(),
                        ),
                        ..Default::default()
                    },
                };
                reporter.replace(status);
                let quick = quick.load(std::sync::atomic::Ordering::Relaxed);
                tokio::time::sleep(if quick { Duration::from_millis(200) } else { Duration::from_secs(1) }).await;
            }
        });
        Self { task, fast }
    }

    /// Ask the service for its status often (a keyboard-and-mouse group runs here: its mail
    /// comes in the status).
    pub fn set_fast(&self, on: bool) {
        self.fast.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    pub async fn disconnect(&self) -> Result<()> {
        expect_ok(Request::Disconnect).await
    }

    /// Apply changed settings: the service restarts the host.
    pub async fn restart(&self) -> Result<()> {
        expect_ok(Request::Restart).await
    }
}

impl Drop for RemoteHost {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Answer the app on the control pipe until the process ends.
pub fn serve(reporter: Reporter, ctl: mpsc::UnboundedSender<Ctl>) {
    #[cfg(windows)]
    tokio::spawn(async move {
        if let Err(e) = imp::serve(reporter, ctl).await {
            tracing::warn!("control pipe: {e:#}");
        }
    });
    #[cfg(not(windows))]
    let _ = (reporter, ctl);
}

#[cfg(windows)]
mod imp {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::ptr::null_mut;

    use anyhow::{Result, anyhow, bail};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};
    use tokio::sync::mpsc;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        CheckTokenMembership, CreateWellKnownSid, PSECURITY_DESCRIPTOR, RevertToSelf, SECURITY_ATTRIBUTES, TOKEN_QUERY,
        WinBuiltinAdministratorsSid,
    };
    use windows_sys::Win32::System::Pipes::ImpersonateNamedPipeClient;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, OpenThreadToken};

    use super::{Request, Response, pipe_name};
    use crate::control::{Ctl, Reporter};

    const ERROR_PIPE_BUSY: i32 = 231;

    pub async fn request(name: &str, req: &Request) -> Result<Response> {
        let mut tries = 0;
        let pipe = loop {
            match ClientOptions::new().open(name) {
                Ok(p) => break p,
                Err(e) if tries < 20 && e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    tries += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e.into()),
            }
        };
        let mut pipe = BufReader::new(pipe);
        let mut line = serde_json::to_string(req)?;
        line.push('\n');
        pipe.get_mut().write_all(line.as_bytes()).await?;
        let mut answer = String::new();
        pipe.read_line(&mut answer).await?;
        Ok(serde_json::from_str(&answer)?)
    }

    /// SYSTEM and Administrators: everything; people signed in at the computer: read and write.
    fn security_descriptor() -> Result<usize> {
        let sddl: Vec<u16> = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)".encode_utf16().chain(Some(0)).collect();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, null_mut())
        };
        if ok == 0 {
            bail!("building the pipe's permissions: {}", std::io::Error::last_os_error());
        }
        // Lives as long as the process (one per host run).
        Ok(sd as usize)
    }

    fn create(name: &str, sd: usize, first: bool) -> std::io::Result<NamedPipeServer> {
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd as PSECURITY_DESCRIPTOR,
            bInheritHandle: 0,
        };
        unsafe {
            ServerOptions::new()
                .first_pipe_instance(first)
                .reject_remote_clients(true)
                .create_with_security_attributes_raw(name, (&mut sa as *mut SECURITY_ATTRIBUTES).cast())
        }
    }

    /// Is the program on the other end of the pipe running elevated as an administrator?
    fn client_is_admin(pipe: &NamedPipeServer) -> bool {
        unsafe {
            if ImpersonateNamedPipeClient(pipe.as_raw_handle() as HANDLE) == 0 {
                return false;
            }
            let mut token: HANDLE = null_mut();
            let opened = OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token);
            RevertToSelf();
            if opened == 0 {
                return false;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let mut sid = [0u8; 68];
            let mut size = sid.len() as u32;
            if CreateWellKnownSid(WinBuiltinAdministratorsSid, null_mut(), sid.as_mut_ptr().cast(), &mut size) == 0 {
                return false;
            }
            let mut member = 0;
            CheckTokenMembership(token.as_raw_handle(), sid.as_mut_ptr().cast(), &mut member) != 0 && member != 0
        }
    }

    async fn answer(mut pipe: NamedPipeServer, reporter: Reporter, ctl: mpsc::UnboundedSender<Ctl>) -> Result<()> {
        let mut line = String::new();
        BufReader::new(&mut pipe).read_line(&mut line).await?;
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(Request::Status) => Response::Status(Box::new(reporter.snapshot())),
            Ok(Request::Disconnect) => {
                let _ = ctl.send(Ctl::Disconnect);
                Response::Ok
            }
            Ok(Request::Restart) if client_is_admin(&pipe) => {
                reporter.event(
                    rdesk_common::t!("Restarting with the new settings", "Reiniciando com as novas configurações"),
                    false,
                );
                let _ = ctl.send(Ctl::Stop);
                Response::Ok
            }
            Ok(Request::Restart) => Response::Error(
                rdesk_common::t!(
                    "only an administrator can restart the host",
                    "só um administrador pode reiniciar o host"
                )
                .into(),
            ),
            Ok(Request::Here { user_id, scope }) => {
                if scope == rdesk_proto::api::Here::Manage && !client_is_admin(&pipe) {
                    Response::Error(
                        rdesk_common::t!(
                            "managing this computer needs administrator rights",
                            "gerenciar este computador exige direitos de administrador"
                        )
                        .into(),
                    )
                } else {
                    match rdesk_common::transport::HostIdentity::load() {
                        Ok(id) => Response::Here(rdesk_common::account::here_proof(&id.secret_key(), user_id, scope)),
                        Err(e) => Response::Error(format!("{e:#}")),
                    }
                }
            }
            Err(e) => Response::Error(format!("bad request: {e}")),
        };
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        pipe.write_all(out.as_bytes()).await?;
        // The app reads the answer in pieces (4 KB at a time through tokio): disconnecting now
        // (tokio's flush waits for nothing) would throw away what it has not read yet, and a
        // status longer than one piece would never arrive (ERROR_PIPE_NOT_CONNECTED). Wait for
        // it to close its end, which it does once it has the whole line.
        let mut rest = [0u8; 64];
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while matches!(pipe.read(&mut rest).await, Ok(n) if n > 0) {}
        })
        .await;
        Ok(())
    }

    pub async fn serve(reporter: Reporter, ctl: mpsc::UnboundedSender<Ctl>) -> Result<()> {
        serve_on(&pipe_name(), reporter, ctl).await
    }

    pub async fn serve_on(name: &str, reporter: Reporter, ctl: mpsc::UnboundedSender<Ctl>) -> Result<()> {
        let sd = security_descriptor()?;
        // `first`: refuse to start if someone else already owns the name.
        let mut next = create(name, sd, true).map_err(|e| anyhow!("creating {name}: {e}"))?;
        loop {
            next.connect().await?;
            let connected = std::mem::replace(&mut next, create(name, sd, false)?);
            let (reporter, ctl) = (reporter.clone(), ctl.clone());
            tokio::spawn(async move {
                if let Err(e) = answer(connected, reporter, ctl).await {
                    tracing::debug!("control pipe client: {e:#}");
                }
            });
        }
    }

    #[cfg(test)]
    mod tests {
        use std::time::Duration;

        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::windows::named_pipe::ClientOptions;
        use tokio::sync::mpsc;

        use super::serve_on;
        use crate::control::Reporter;
        use crate::ipc::Response;

        /// A status longer than one read of the app's pipe (4 KB in mio) still arrives whole: the
        /// host must not disconnect while the app has the rest still to read.
        #[tokio::test]
        async fn a_status_longer_than_one_read_arrives_whole() {
            let name = format!(r"\\.\pipe\rdesk-host-test-{}", std::process::id());
            let (ctl, _ctl_rx) = mpsc::unbounded_channel();
            let reporter = Reporter::silent();
            for i in 0..crate::control::MAX_EVENTS {
                reporter.event(format!("event number {i} of a host that has run for a while"), false);
            }
            assert!(serde_json::to_string(&reporter.snapshot()).unwrap().len() > 8 * 1024);
            let served = name.clone();
            tokio::spawn(async move { serve_on(&served, reporter, ctl).await });
            for round in 0..5 {
                let pipe = loop {
                    match ClientOptions::new().open(&name) {
                        Ok(p) => break p,
                        Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
                    }
                };
                let mut pipe = BufReader::new(pipe);
                pipe.get_mut().write_all(b"{\"cmd\":\"status\"}\n").await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
                let mut answer = String::new();
                pipe.read_line(&mut answer).await.unwrap();
                assert!(
                    matches!(serde_json::from_str(&answer), Ok(Response::Status(_))),
                    "round {round}: {answer:?}"
                );
            }
        }
    }
}
