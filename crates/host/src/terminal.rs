//! The remote terminal: a shell in a pseudo-terminal (ConPTY on Windows, a pty elsewhere)
//! wired to one stream. [`TermClient`] messages come in (keys, size), [`TermHost`] messages
//! go out (output, exit). The host started by the Windows service runs this in a helper
//! started as the signed-in user, so the shell is theirs, not SYSTEM's.

use std::io::{Read, Write};

use anyhow::{Result, anyhow};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use rdesk_common::{t, tf};
use rdesk_proto::{MAX_SMALL_MSG, TermClient, TermHost, expect_msg, read_msg, write_msg};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize { rows: rows.clamp(2, 500), cols: cols.clamp(10, 1000), pixel_width: 0, pixel_height: 0 }
}

/// The shell to start, and its name.
fn shell() -> (String, CommandBuilder) {
    if cfg!(windows) {
        let mut cmd = CommandBuilder::new("powershell.exe");
        cmd.arg("-NoLogo");
        if let Some(home) = std::env::var_os("USERPROFILE") {
            cmd.cwd(home);
        }
        ("PowerShell".into(), cmd)
    } else {
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env("TERM", "xterm-256color");
        if let Some(home) = std::env::var_os("HOME") {
            cmd.cwd(home);
        }
        let name = std::env::var("SHELL").ok().and_then(|s| s.rsplit('/').next().map(str::to_string));
        (name.unwrap_or_else(|| "shell".into()), cmd)
    }
}

fn user() -> String {
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_default()
}

/// Run one terminal session on `r`/`w` (after the `StreamOpen::Terminal` tag).
pub async fn serve<R, W>(r: &mut R, w: &mut W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let first = expect_msg::<_, TermClient>(r, MAX_SMALL_MSG).await?;
    serve_from(first, r, w).await
}

/// [`serve`], its first message already read.
pub async fn serve_from<R, W>(first: TermClient, r: &mut R, w: &mut W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    if let TermClient::Exec { command, cwd } = first {
        return exec(&command, cwd.as_deref(), r, w).await;
    }
    let Some((cols, rows, admin)) = first.start() else {
        return Err(anyhow!("a terminal starts with its size"));
    };
    // This process runs the shell: as administrator only if it has those rights itself
    // (the service starts it so; see `win::files::terminal_as_user`).
    if admin && !(cfg!(windows) && crate::elevation::is_elevated()) {
        let why = if cfg!(windows) {
            t!(
                "a terminal as administrator needs rdesk installed as a service on that computer",
                "um terminal como administrador precisa do rdesk instalado como serviço nesse computador"
            )
        } else {
            t!(
                "a terminal as administrator is only for Windows (use sudo)",
                "um terminal como administrador é só para Windows (use sudo)"
            )
        };
        write_msg(w, &TermHost::Error(why.into())).await?;
        return Ok(());
    }
    // The terminal is a ConPTY, from Windows 10 1809; commands (Exec) need none.
    if cfg!(target_vendor = "win7") {
        let why = t!(
            "Windows 7 has no terminal for rdesk (commands still run)",
            "o Windows 7 não tem terminal para o rdesk (comandos continuam rodando)"
        );
        write_msg(w, &TermHost::Error(why.into())).await?;
        return Ok(());
    }
    let started = (|| {
        let pair = native_pty_system().openpty(size(cols, rows)).map_err(|e| anyhow!("opening a terminal: {e}"))?;
        let (name, cmd) = shell();
        let child = pair.slave.spawn_command(cmd).map_err(|e| anyhow!("starting {name}: {e}"))?;
        drop(pair.slave);
        let reader = pair.master.try_clone_reader().map_err(|e| anyhow!("{e}"))?;
        let writer = pair.master.take_writer().map_err(|e| anyhow!("{e}"))?;
        anyhow::Ok((name, pair.master, child, reader, writer))
    })();
    let (name, master, mut child, mut reader, mut writer) = match started {
        Ok(s) => s,
        Err(e) => {
            write_msg(w, &TermHost::Error(format!("{e:#}"))).await?;
            return Ok(());
        }
    };
    let mut killer = child.clone_killer();
    // Resizing happens between awaits; the lock is never held across one.
    let master = std::sync::Mutex::new(master);
    let user = if admin { tf!("{} (administrator)", "{} (administrador)", user()) } else { user() };
    write_msg(w, &TermHost::Started { shell: name, user }).await?;

    // The pty's blocking ends, on their own threads.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 || out_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let (exit_tx, mut exit_rx) = oneshot::channel::<u32>();
    std::thread::spawn(move || {
        let code = child.wait().map(|s| s.exit_code()).unwrap_or(1);
        let _ = exit_tx.send(code);
    });
    let (in_tx, in_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = in_rx.recv() {
            if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    });

    // Keys and sizes in; output and the exit out. Whichever side ends first ends it.
    let keys = async {
        while let Some(m) = read_msg::<_, TermClient>(r, MAX_SMALL_MSG).await? {
            match m {
                TermClient::Input(bytes) => {
                    let _ = in_tx.send(bytes);
                }
                TermClient::Resize { cols, rows } => {
                    let _ = master.lock().unwrap().resize(size(cols, rows));
                }
                _ => {}
            }
        }
        anyhow::Ok(())
    };
    let output = async {
        let mut reading = true;
        loop {
            tokio::select! {
                out = out_rx.recv(), if reading => match out {
                    Some(bytes) => write_msg(w, &TermHost::Output(bytes)).await?,
                    None => reading = false,
                },
                code = &mut exit_rx => {
                    // What the shell printed last.
                    while let Ok(bytes) = out_rx.try_recv() {
                        write_msg(w, &TermHost::Output(bytes)).await?;
                    }
                    write_msg(w, &TermHost::Exited(code.unwrap_or(1))).await?;
                    w.flush().await?;
                    return anyhow::Ok(());
                }
            }
        }
    };
    let result = tokio::select! {
        r = keys => r,
        r = output => r,
    };
    // The client closed the window (or the stream broke): end the shell.
    let _ = killer.kill();
    result
}

/// Base64 (standard, padded), for PowerShell's `-EncodedCommand`.
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n =
            (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The shell that runs a [`TermClient::Exec`] command: PowerShell on Windows (its output in
/// UTF-8, and an exit code that says whether the last command failed), bash elsewhere (sh
/// without it), as a login shell like the terminal's, so the user's PATH is there.
fn exec_command(command: &str) -> tokio::process::Command {
    if cfg!(windows) {
        let script = format!(
            "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n$OutputEncoding = [System.Text.Encoding]::UTF8\n\
             {command}\nif ($?) {{ exit 0 }} elseif ($LASTEXITCODE) {{ exit $LASTEXITCODE }} else {{ exit 1 }}\n"
        );
        let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut c = tokio::process::Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-EncodedCommand"]);
        c.arg(base64(&utf16));
        #[cfg(windows)]
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    } else {
        let shell = if std::path::Path::new("/bin/bash").exists() { "/bin/bash" } else { "/bin/sh" };
        let mut c = tokio::process::Command::new(shell);
        c.args(["-lc", command]);
        #[cfg(unix)]
        c.process_group(0);
        c
    }
}

/// Stop what a command started too (its children), not only its shell.
fn kill_tree(pid: Option<u32>) {
    let Some(pid) = pid else { return };
    let r = if cfg!(windows) {
        std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output()
    } else {
        std::process::Command::new("kill").args(["-KILL", "--", &format!("-{pid}")]).output()
    };
    if let Err(e) = r {
        tracing::debug!("stopping command {pid}: {e}");
    }
}

/// [`TermClient::Exec`]: the command, its standard output and errors apart, then its exit
/// code. The client closing the stream stops it.
async fn exec<R, W>(command: &str, cwd: Option<&str>, r: &mut R, w: &mut W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    let mut cmd = exec_command(command);
    cmd.current_dir(rdesk_common::files::expand_home(cwd.unwrap_or("~")))
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            write_msg(w, &TermHost::Error(tf!("could not run it: {e}", "não foi possível executar: {e}"))).await?;
            return Ok(());
        }
    };
    let shell = if cfg!(windows) { "PowerShell" } else { "shell" };
    write_msg(w, &TermHost::Started { shell: shell.into(), user: user() }).await?;
    let pid = child.id();
    let (mut out, mut err) = (child.stdout.take().expect("piped"), child.stderr.take().expect("piped"));
    let (mut ob, mut eb) = (vec![0u8; 16 * 1024], vec![0u8; 16 * 1024]);
    let (mut out_open, mut err_open) = (true, true);
    let run = async {
        while out_open || err_open {
            tokio::select! {
                n = out.read(&mut ob), if out_open => match n {
                    Ok(0) | Err(_) => out_open = false,
                    Ok(n) => write_msg(w, &TermHost::Output(ob[..n].to_vec())).await?,
                },
                n = err.read(&mut eb), if err_open => match n {
                    Ok(0) | Err(_) => err_open = false,
                    Ok(n) => write_msg(w, &TermHost::ErrOutput(eb[..n].to_vec())).await?,
                },
            }
        }
        let status = child.wait().await?;
        let code = status.code().map_or(255, |c| c as u32);
        write_msg(w, &TermHost::Exited(code)).await?;
        w.flush().await?;
        anyhow::Ok(())
    };
    // Nothing more comes from the client: its end closing means stop.
    let stopped = async { while let Ok(Some(_)) = read_msg::<_, TermClient>(r, MAX_SMALL_MSG).await {} };
    tokio::select! {
        res = run => res,
        _ = stopped => {
            kill_tree(pid);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn base64_matches() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    /// A command without a terminal: its output and errors apart, and its exit code.
    #[tokio::test(flavor = "multi_thread")]
    async fn exec_runs_a_command() {
        let (client, host) = tokio::io::duplex(1 << 16);
        let (mut hr, mut hw) = tokio::io::split(host);
        let server = tokio::spawn(async move { serve(&mut hr, &mut hw).await });
        let (mut cr, mut cw) = tokio::io::split(client);
        let command = if cfg!(windows) {
            "Write-Output 'hello'; [Console]::Error.WriteLine('oops'); exit 3"
        } else {
            "echo hello; echo oops >&2; exit 3"
        };
        write_msg(&mut cw, &TermClient::Exec { command: command.into(), cwd: None }).await.unwrap();
        let (mut out, mut err, mut code) = (Vec::new(), Vec::new(), None);
        while code.is_none() {
            match tokio::time::timeout(Duration::from_secs(60), read_msg::<_, TermHost>(&mut cr, MAX_SMALL_MSG))
                .await
                .expect("the command did not end")
                .unwrap()
            {
                Some(TermHost::Output(b)) => out.extend(b),
                Some(TermHost::ErrOutput(b)) => err.extend(b),
                Some(TermHost::Exited(c)) => code = Some(c),
                Some(TermHost::Started { .. }) => {}
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(code, Some(3));
        assert_eq!(String::from_utf8_lossy(&out).trim(), "hello");
        assert!(String::from_utf8_lossy(&err).contains("oops"));
        drop(cw);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }

    /// The pty and the shell on their own, over an in-memory pipe.
    #[tokio::test(flavor = "multi_thread")]
    async fn shell_starts_and_answers() {
        let (client, host) = tokio::io::duplex(1 << 16);
        let (mut hr, mut hw) = tokio::io::split(host);
        let server = tokio::spawn(async move { serve(&mut hr, &mut hw).await });
        let (mut cr, mut cw) = tokio::io::split(client);
        write_msg(&mut cw, &TermClient::Start { cols: 100, rows: 30 }).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(15), read_msg::<_, TermHost>(&mut cr, MAX_SMALL_MSG))
            .await
            .expect("nothing from the terminal")
            .unwrap()
            .unwrap();
        assert!(matches!(first, TermHost::Started { .. }), "{first:?}");
        write_msg(&mut cw, &TermClient::Input(b"exit\r".to_vec())).await.unwrap();
        let mut code = None;
        while code.is_none() {
            match tokio::time::timeout(Duration::from_secs(20), read_msg::<_, TermHost>(&mut cr, MAX_SMALL_MSG))
                .await
                .expect("the shell did not exit")
                .unwrap()
            {
                Some(TermHost::Exited(c)) => code = Some(c),
                // ConPTY asks where the cursor is before it goes on: answer like a terminal.
                Some(TermHost::Output(b)) => {
                    if b.windows(4).any(|w| w == b"\x1b[6n") {
                        write_msg(&mut cw, &TermClient::Input(b"\x1b[1;1R".to_vec())).await.unwrap();
                    }
                }
                Some(_) => {}
                None => panic!("closed without an exit code"),
            }
        }
        assert_eq!(code, Some(0));
        drop(cw);
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
    }
}
