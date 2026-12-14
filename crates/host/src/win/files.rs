//! File transfers with the rights of whoever is signed in. The host started by the service
//! runs as SYSTEM, which may read and write anything; files are instead handled by a
//! helper (`rdesk host file-helper`) started as the signed-in user, so a session sees
//! exactly what that person sees and received files belong to them.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use rdesk_proto::{DirEntry, TermClient, TermHost};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::proc::{self, Env, Spawned};

fn helper(args: &[&str], stdin: bool, admin: bool) -> Result<Spawned> {
    let session = proc::console_session().ok_or_else(|| anyhow!("nobody is at this computer's screen"))?;
    let token = if admin { proc::admin_token(session)? } else { proc::user_token(session)? };
    let exe = std::env::current_exe().context("finding rdesk.exe")?;
    let mut all = vec!["host", "file-helper"];
    all.extend_from_slice(args);
    proc::spawn(&token, &exe, &all, Env::OfUser, stdin, true)
}

async fn reap(sp: &Spawned) {
    for _ in 0..50 {
        if let Some(code) = sp.child.try_wait() {
            if code != 0 {
                tracing::warn!("file helper exited with code {code}");
            }
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    sp.child.kill();
}

/// [`rdesk_common::files::serve`], run by the helper; this side only relays the stream.
/// `req` (already read here, to check it) goes to the helper ahead of the rest.
pub async fn serve_as_user<R, W>(req: rdesk_proto::FileReq, r: &mut R, w: &mut W, inbox: Option<&Path>) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let inbox = inbox.map(|p| p.to_string_lossy().into_owned());
    let mut args = vec!["serve"];
    if let Some(dir) = &inbox {
        args.extend(["--inbox", dir]);
    }
    let mut head = Vec::new();
    rdesk_proto::write_msg(&mut head, &req).await?;
    relay_as_user(&args, head, false, r, w).await
}

/// A terminal ([`crate::terminal::serve`]) in a helper started as the signed-in user,
/// with their administrator rights if `first` asks for them. `first` (already read here,
/// to choose) goes to the helper ahead of the rest.
pub async fn terminal_as_user<R, W>(first: TermClient, r: &mut R, w: &mut W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let admin = first.start().is_some_and(|s| s.2);
    let mut head = Vec::new();
    rdesk_proto::write_msg(&mut head, &first).await?;
    match relay_as_user(&["terminal"], head, admin, r, w).await {
        Err(e) if admin => {
            // Not an administrator, say: tell the client why.
            rdesk_proto::write_msg(w, &TermHost::Error(format!("{e:#}"))).await?;
            Ok(())
        }
        other => other,
    }
}

/// [`terminal_as_user`] for a kept shell ([`crate::shells`]): the helper's pipes, `first`
/// (`Start` or `StartAdmin`) already sent. Closing its input ends it.
pub async fn terminal_backend_as_user(first: TermClient) -> Result<crate::shells::Backend> {
    let admin = first.start().is_some_and(|s| s.2);
    let mut sp = helper(&["terminal"], true, admin)?;
    let mut to = tokio::fs::File::from_std(sp.stdin.take().expect("piped stdin"));
    let from = tokio::fs::File::from_std(sp.stdout.take().expect("piped stdout"));
    rdesk_proto::write_msg(&mut to, &first).await?;
    to.flush().await?;
    Ok(crate::shells::Backend {
        from: Box::new(from),
        to: Box::new(to),
        done: Box::pin(async move { reap(&sp).await }),
    })
}

/// Start `rdesk host file-helper <args>` as the signed-in user (with their administrator
/// rights if `admin`), send it `head`, then relay one stream to it.
async fn relay_as_user<R, W>(args: &[&str], head: Vec<u8>, admin: bool, r: &mut R, w: &mut W) -> Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut sp = helper(args, true, admin)?;
    let mut to_helper = tokio::fs::File::from_std(sp.stdin.take().expect("piped stdin"));
    let mut from_helper = tokio::fs::File::from_std(sp.stdout.take().expect("piped stdout"));
    let send = async {
        let _ = to_helper.write_all(&head).await;
        // The client may keep its side open while it waits for the answer: once its data is
        // in, close the helper's input and wait for the other direction to finish.
        let _ = tokio::io::copy(r, &mut to_helper).await;
        let _ = to_helper.flush().await;
        drop(to_helper);
        std::future::pending::<()>().await
    };
    let result = tokio::select! {
        r = tokio::io::copy(&mut from_helper, w) => r.map(|_| ()).map_err(Into::into),
        _ = send => unreachable!(),
    };
    reap(&sp).await;
    result
}

/// [`rdesk_common::files::list_dir`] as the signed-in user.
pub async fn list_as_user(path: &str) -> Result<(String, Vec<DirEntry>), String> {
    let run = async {
        let mut sp = helper(&["list", path], false, false)?;
        let mut out = Vec::new();
        tokio::fs::File::from_std(sp.stdout.take().expect("piped stdout")).read_to_end(&mut out).await?;
        reap(&sp).await;
        serde_json::from_slice::<Result<(String, Vec<DirEntry>), String>>(&out).context("reading the file helper")
    };
    match tokio::time::timeout(Duration::from_secs(20), run).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(format!("{e:#}")),
        Err(_) => Err("listing the folder took too long".into()),
    }
}
