//! Shells that outlive a dropped link. A terminal opened with [`TermClient::StartKept`]
//! keeps running when its stream breaks: its output goes on into a bounded backlog, and
//! the same session takes it back with [`TermClient::Reattach`], getting what it missed.
//! It ends for real when the user closes it, the session ends normally, the shell exits
//! (the client is told once it is back), or nobody came back within the grace period.
//!
//! The shell itself runs behind a [`Backend`] speaking the plain terminal protocol: in this
//! process ([`Backend::local`], [`crate::terminal::serve_from`]) or in the helper the
//! Windows service starts as the signed-in user. Ending a shell is closing its input.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use rdesk_common::t;
use rdesk_proto::{MAX_SMALL_MSG, SessionId, TermClient, TermHost, read_msg, write_msg};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

/// How much output a kept shell holds for a client that comes back.
pub const BACKLOG: usize = 512 * 1024;

/// Replayed output goes in pieces of this size (messages on a terminal stream are small).
const REPLAY_CHUNK: usize = 32 * 1024;

/// What runs one shell: the terminal protocol to it ([`TermClient`]) and from it
/// ([`TermHost`]), its first message already sent, and what to wait for once it is over.
pub struct Backend {
    pub from: Box<dyn AsyncRead + Send + Unpin>,
    pub to: Box<dyn AsyncWrite + Send + Unpin>,
    pub done: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl Backend {
    /// The shell in this process, behind an in-memory pipe. `first`: `Start` or `StartAdmin`.
    pub fn local(first: TermClient) -> Backend {
        let (ours, theirs) = tokio::io::duplex(1 << 16);
        let (mut r, mut w) = tokio::io::split(theirs);
        let task = tokio::spawn(async move {
            if let Err(e) = crate::terminal::serve_from(first, &mut r, &mut w).await {
                tracing::debug!("kept shell: {e:#}");
            }
            let _ = w.shutdown().await;
        });
        let (from, to) = tokio::io::split(ours);
        Backend {
            from: Box::new(from),
            to: Box::new(to),
            done: Box::pin(async move {
                let _ = task.await;
            }),
        }
    }
}

/// The shells of this host that outlive their stream.
pub struct Shells {
    grace: Duration,
    backlog: usize,
    map: Mutex<HashMap<u64, Arc<Kept>>>,
}

/// One kept shell.
struct Kept {
    id: u64,
    session: SessionId,
    admin: bool,
    /// As `Started` said it: the shell, and as whom.
    shell: String,
    user: String,
    state: Mutex<State>,
}

struct State {
    /// The last of its output, and how much it has written in all.
    backlog: VecDeque<u8>,
    total: u64,
    /// The stream it is attached to, if any, and which attachment that is (each one, and
    /// each drop, counts one more).
    client: Option<mpsc::UnboundedSender<TermHost>>,
    epoch: u64,
    /// Keys and sizes to the shell; `None` once it is closed (the shell then ends).
    to_shell: Option<mpsc::UnboundedSender<TermClient>>,
    /// It ended (`Exited` or `Error`) while nobody was attached: told to the client that
    /// comes back.
    end: Option<TermHost>,
}

/// How an attachment ended.
enum Outcome {
    /// The client closed the terminal (or finished its stream): end the shell.
    Closed,
    /// The shell ended, and the client was told.
    Ended,
    /// Another stream took the shell over.
    Superseded,
}

impl Shells {
    /// Shells kept `grace` after their stream drops, with `backlog` bytes of output each.
    pub fn new(grace: Duration, backlog: usize) -> Arc<Self> {
        Arc::new(Self { grace, backlog, map: Mutex::new(HashMap::new()) })
    }

    /// Start a kept shell on `backend` for `session` and attach it to this stream until it
    /// ends, the client closes it, or the stream breaks (then it waits for a reattach).
    /// `count(+1/-1, admin)` follows the attachment.
    #[allow(clippy::too_many_arguments)]
    pub async fn start<R, W, C>(
        self: &Arc<Self>,
        session: SessionId,
        admin: bool,
        mut backend: Backend,
        count: &C,
        r: &mut R,
        w: &mut W,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
        C: Fn(i32, bool),
    {
        // The shell says it runs (or why not) before anything else.
        let (shell, user) = match read_msg::<_, TermHost>(&mut backend.from, MAX_SMALL_MSG).await {
            Ok(Some(TermHost::Started { shell, user })) => (shell, user),
            other => {
                let why = match other {
                    Ok(Some(TermHost::Error(e))) => e,
                    Ok(Some(m)) => format!("unexpected {m:?}"),
                    Ok(None) => t!("the shell did not start", "o shell não iniciou").into(),
                    Err(e) => format!("{e:#}"),
                };
                write_msg(w, &TermHost::Error(why)).await?;
                tokio::spawn(backend.done);
                return Ok(());
            }
        };
        let (to_tx, to_rx) = mpsc::unbounded_channel();
        let (tx, rx) = mpsc::unbounded_channel();
        let id = {
            let mut map = self.map.lock().unwrap();
            let id = loop {
                let id = rand::random::<u64>();
                if id != 0 && !map.contains_key(&id) {
                    break id;
                }
            };
            let state = State {
                backlog: VecDeque::new(),
                total: 0,
                client: Some(tx),
                epoch: 1,
                to_shell: Some(to_tx),
                end: None,
            };
            let kept = Kept { id, session, admin, shell: shell.clone(), user: user.clone(), state: Mutex::new(state) };
            map.insert(id, Arc::new(kept));
            id
        };
        let kept = self.get(id).expect("just added");
        self.spawn_pumps(kept.clone(), backend, to_rx);
        write_msg(w, &TermHost::Started { shell, user }).await?;
        write_msg(w, &TermHost::Kept { id }).await?;
        count(1, admin);
        let r = self.attached(&kept, 1, rx, r, w).await;
        count(-1, admin);
        r
    }

    /// Take back kept shell `id` of `session` on this stream: the output since `seen`
    /// (what still fits the backlog), then as [`Shells::start`]. `admin_refused`: why this
    /// session may not have a terminal as administrator, if it may not.
    #[allow(clippy::too_many_arguments)]
    pub async fn reattach<R, W, C>(
        self: &Arc<Self>,
        session: SessionId,
        id: u64,
        seen: u64,
        size: (u16, u16),
        admin_refused: Option<&str>,
        count: &C,
        r: &mut R,
        w: &mut W,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
        C: Fn(i32, bool),
    {
        // Another session's shell is as unknown as one that is gone.
        let Some(kept) = self.get(id).filter(|k| k.session == session) else {
            let why =
                t!("this shell is no longer open on that computer", "este shell não está mais aberto nesse computador");
            write_msg(w, &TermHost::Error(why.into())).await?;
            return Ok(());
        };
        if kept.admin
            && let Some(why) = admin_refused
        {
            write_msg(w, &TermHost::Error(why.into())).await?;
            return Ok(());
        }
        let (tx, rx) = mpsc::unbounded_channel();
        let (from, replay, end, epoch) = {
            let mut st = kept.state.lock().unwrap();
            let first = st.total - st.backlog.len() as u64;
            let from = seen.clamp(first, st.total);
            let replay: Vec<u8> = st.backlog.iter().skip((from - first) as usize).copied().collect();
            let end = st.end.take();
            st.epoch += 1;
            if end.is_none() {
                // Whatever stream had it is done (its writer stops as its channel closes).
                st.client = Some(tx);
                if let Some(to) = &st.to_shell {
                    let _ = to.send(TermClient::Resize { cols: size.0, rows: size.1 });
                }
            }
            (from, replay, end, st.epoch)
        };
        write_msg(w, &TermHost::Reattached { shell: kept.shell.clone(), user: kept.user.clone(), from }).await?;
        for piece in replay.chunks(REPLAY_CHUNK) {
            write_msg(w, &TermHost::Replay(piece.to_vec())).await?;
        }
        if let Some(end) = end {
            // It ended while the link was down: say how, and that is the end of it.
            self.remove(id);
            write_msg(w, &end).await?;
            w.flush().await?;
            return Ok(());
        }
        count(1, kept.admin);
        let r = self.attached(&kept, epoch, rx, r, w).await;
        count(-1, kept.admin);
        r
    }

    /// End every kept shell of `session` (it ended normally, or was ended here).
    pub fn close_session(&self, session: &SessionId) {
        let gone: Vec<Arc<Kept>> = {
            let mut map = self.map.lock().unwrap();
            let ids: Vec<u64> = map.values().filter(|k| &k.session == session).map(|k| k.id).collect();
            ids.into_iter().filter_map(|id| map.remove(&id)).collect()
        };
        for k in gone {
            k.close();
        }
    }

    /// End every kept shell (the host stops).
    pub fn close_all(&self) {
        let gone: Vec<Arc<Kept>> = self.map.lock().unwrap().drain().map(|(_, k)| k).collect();
        for k in gone {
            k.close();
        }
    }

    /// How many shells are kept (open, attached or not).
    pub fn len(&self) -> usize {
        self.map.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn get(&self, id: u64) -> Option<Arc<Kept>> {
        self.map.lock().unwrap().get(&id).cloned()
    }

    fn remove(&self, id: u64) -> Option<Arc<Kept>> {
        self.map.lock().unwrap().remove(&id)
    }

    /// End shell `id` now.
    fn close(&self, id: u64) {
        if let Some(k) = self.remove(id) {
            k.close();
        }
    }

    /// The shell's output into its backlog (and to the stream attached), and keys and sizes
    /// to it, until it ends.
    fn spawn_pumps(
        self: &Arc<Self>,
        kept: Arc<Kept>,
        backend: Backend,
        mut to_rx: mpsc::UnboundedReceiver<TermClient>,
    ) {
        let Backend { mut from, mut to, done } = backend;
        tokio::spawn(async move {
            while let Some(m) = to_rx.recv().await {
                if write_msg(&mut to, &m).await.is_err() {
                    break;
                }
            }
            // Its input closed: the shell ends.
            let _ = to.shutdown().await;
        });
        let me = self.clone();
        let cap = self.backlog;
        tokio::spawn(async move {
            let end = loop {
                match read_msg::<_, TermHost>(&mut from, MAX_SMALL_MSG).await {
                    Ok(Some(TermHost::Output(bytes))) => kept.output(bytes, cap),
                    Ok(Some(m @ (TermHost::Exited(_) | TermHost::Error(_)))) => break m,
                    Ok(Some(_)) => {}
                    Ok(None) | Err(_) => break TermHost::Error(t!("the shell stopped", "o shell parou").into()),
                };
            };
            let told = {
                let mut st = kept.state.lock().unwrap();
                st.to_shell = None;
                match &st.client {
                    Some(c) => c.send(end).is_ok(),
                    None => {
                        st.end = Some(end);
                        false
                    }
                }
            };
            if told {
                me.remove(kept.id);
            }
            done.await;
        });
    }

    /// Relay between the stream and the shell until the attachment ends; a broken stream
    /// leaves the shell waiting for a reattach.
    async fn attached<R, W>(
        self: &Arc<Self>,
        kept: &Arc<Kept>,
        epoch: u64,
        mut rx: mpsc::UnboundedReceiver<TermHost>,
        r: &mut R,
        w: &mut W,
    ) -> Result<()>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let keys = async {
            loop {
                match read_msg::<_, TermClient>(r, MAX_SMALL_MSG).await? {
                    Some(m @ (TermClient::Input(_) | TermClient::Resize { .. })) => kept.send(m),
                    Some(TermClient::Close) | None => return anyhow::Ok(Outcome::Closed),
                    Some(_) => {}
                }
            }
        };
        let output = async {
            while let Some(m) = rx.recv().await {
                let last = matches!(m, TermHost::Exited(_) | TermHost::Error(_));
                write_msg(w, &m).await?;
                if last {
                    w.flush().await?;
                    return anyhow::Ok(Outcome::Ended);
                }
            }
            Ok(Outcome::Superseded)
        };
        let outcome = tokio::select! {
            o = keys => o,
            o = output => o,
        };
        match outcome {
            Ok(Outcome::Closed) => self.close(kept.id),
            Ok(Outcome::Ended | Outcome::Superseded) => {}
            Err(e) => {
                tracing::debug!("terminal {:x}: stream lost ({e:#}); kept for {:?}", kept.id, self.grace);
                self.detach(kept, epoch);
            }
        }
        Ok(())
    }

    /// The stream of attachment `epoch` broke: the shell waits for the grace period.
    fn detach(self: &Arc<Self>, kept: &Arc<Kept>, epoch: u64) {
        {
            let mut st = kept.state.lock().unwrap();
            if st.epoch != epoch {
                return;
            }
            st.client = None;
            st.epoch += 1;
        }
        let epoch = epoch + 1;
        let (me, kept) = (self.clone(), kept.clone());
        tokio::spawn(async move {
            tokio::time::sleep(me.grace).await;
            let expired = kept.state.lock().unwrap().epoch == epoch;
            if expired {
                tracing::info!("terminal {:x}: nobody came back for it, closing", kept.id);
                me.close(kept.id);
            }
        });
    }
}

impl Kept {
    fn output(&self, bytes: Vec<u8>, cap: usize) {
        let mut st = self.state.lock().unwrap();
        st.total += bytes.len() as u64;
        st.backlog.extend(&bytes);
        let over = st.backlog.len().saturating_sub(cap);
        st.backlog.drain(..over);
        if let Some(c) = &st.client {
            let _ = c.send(TermHost::Output(bytes));
        }
    }

    fn send(&self, m: TermClient) {
        if let Some(to) = &self.state.lock().unwrap().to_shell {
            let _ = to.send(m);
        }
    }

    /// Close its input (the shell ends) and let go of the stream.
    fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.to_shell = None;
        st.client = None;
        st.epoch += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{DuplexStream, ReadHalf, WriteHalf};

    /// A pretend shell: it prints "hi", then echoes what it is sent, `exit` ends it.
    fn echo(first: TermClient) -> Backend {
        assert!(first.start().is_some());
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (mut r, mut w) = tokio::io::split(theirs);
        let task = tokio::spawn(async move {
            write_msg(&mut w, &TermHost::Started { shell: "echo".into(), user: "ana".into() }).await.unwrap();
            write_msg(&mut w, &TermHost::Output(b"hi".to_vec())).await.unwrap();
            while let Ok(Some(m)) = read_msg::<_, TermClient>(&mut r, MAX_SMALL_MSG).await {
                match m {
                    TermClient::Input(b) if b == b"exit" => {
                        let _ = write_msg(&mut w, &TermHost::Exited(3)).await;
                        return true;
                    }
                    TermClient::Input(b) => write_msg(&mut w, &TermHost::Output(b)).await.unwrap(),
                    _ => {}
                }
            }
            // Its input closed: "killed".
            false
        });
        let (from, to) = tokio::io::split(ours);
        let done = Box::pin(async move {
            let _ = task.await;
        });
        Backend { from: Box::new(from), to: Box::new(to), done }
    }

    type Client = (ReadHalf<DuplexStream>, WriteHalf<DuplexStream>);

    const SESSION: SessionId = [7; 16];

    /// The host's side of a terminal stream, run like a session does, and the client's.
    fn stream(
        shells: &Arc<Shells>,
        first: TermClient,
        session: SessionId,
        admin_refused: Option<&'static str>,
    ) -> (Client, tokio::task::JoinHandle<()>) {
        let (client, host) = tokio::io::duplex(1 << 20);
        let shells = shells.clone();
        let task = tokio::spawn(async move {
            let (mut r, mut w) = tokio::io::split(host);
            let _ = match first {
                TermClient::Reattach { id, seen, cols, rows } => {
                    shells.reattach(session, id, seen, (cols, rows), admin_refused, &|_, _| {}, &mut r, &mut w).await
                }
                TermClient::StartKept { admin, .. } => {
                    shells
                        .start(
                            session,
                            admin,
                            echo(TermClient::Start { cols: 80, rows: 24 }),
                            &|_, _| {},
                            &mut r,
                            &mut w,
                        )
                        .await
                }
                _ => unreachable!(),
            };
            let _ = w.shutdown().await;
        });
        (tokio::io::split(client), task)
    }

    async fn next(c: &mut Client) -> TermHost {
        tokio::time::timeout(Duration::from_secs(5), read_msg::<_, TermHost>(&mut c.0, MAX_SMALL_MSG))
            .await
            .expect("nothing came")
            .unwrap()
            .expect("the stream ended")
    }

    async fn send(c: &mut Client, m: TermClient) {
        write_msg(&mut c.1, &m).await.unwrap();
    }

    /// Start a kept shell; its id once it printed "hi".
    async fn start(shells: &Arc<Shells>, admin: bool) -> (Client, tokio::task::JoinHandle<()>, u64) {
        let (mut c, task) = stream(shells, TermClient::StartKept { cols: 80, rows: 24, admin }, SESSION, None);
        assert!(matches!(next(&mut c).await, TermHost::Started { .. }));
        let TermHost::Kept { id } = next(&mut c).await else { panic!("no id") };
        assert_eq!(next(&mut c).await, TermHost::Output(b"hi".to_vec()));
        (c, task, id)
    }

    /// Break the stream the way a dropped link does (an error, not a clean end), and wait
    /// until the host has let go of it.
    async fn drop_link(shells: &Arc<Shells>, id: u64, mut c: Client) {
        c.1.write_all(&[9, 0]).await.unwrap();
        drop(c);
        let kept = shells.get(id).unwrap();
        wait_until("still attached", || kept.state.lock().unwrap().client.is_none()).await;
    }

    async fn wait_until(what: &str, f: impl Fn() -> bool) {
        for _ in 0..200 {
            if f() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    #[tokio::test]
    async fn reattach_gets_what_was_missed() {
        let shells = Shells::new(Duration::from_secs(60), BACKLOG);
        let (mut c, task, id) = start(&shells, false).await;
        send(&mut c, TermClient::Input(b"one".to_vec())).await;
        assert_eq!(next(&mut c).await, TermHost::Output(b"one".to_vec()));
        // The link drops (the attachment's task goes with it, as with a dead connection).
        let kept = shells.get(id).unwrap();
        drop_link(&shells, id, c).await;
        let _ = task.await;
        assert_eq!(shells.len(), 1, "kept");
        // Nobody to tell: the "shell" still runs; what it prints now is kept.
        kept.send(TermClient::Input(b"two".to_vec()));
        wait_until("the output was not kept", || kept.state.lock().unwrap().total == 8).await;

        // Back, having seen "hi" and "one" (5 bytes): only "two" comes again.
        let (mut c, _task) = stream(&shells, TermClient::Reattach { id, seen: 5, cols: 90, rows: 30 }, SESSION, None);
        assert_eq!(next(&mut c).await, TermHost::Reattached { shell: "echo".into(), user: "ana".into(), from: 5 });
        assert_eq!(next(&mut c).await, TermHost::Replay(b"two".to_vec()));
        // And it is live again.
        send(&mut c, TermClient::Input(b"three".to_vec())).await;
        assert_eq!(next(&mut c).await, TermHost::Output(b"three".to_vec()));
        send(&mut c, TermClient::Input(b"exit".to_vec())).await;
        assert_eq!(next(&mut c).await, TermHost::Exited(3));
        wait_until("an exited shell stays", || shells.is_empty()).await;
    }

    #[tokio::test]
    async fn the_backlog_keeps_the_latest() {
        let shells = Shells::new(Duration::from_secs(60), 8);
        let (c, _task, id) = start(&shells, false).await;
        let kept = shells.get(id).unwrap();
        drop_link(&shells, id, c).await;
        kept.send(TermClient::Input(b"0123456789".to_vec()));
        wait_until("the output was not kept", || kept.state.lock().unwrap().total == 12).await;
        // Seen only "hi": 10 bytes came since, 8 are kept; the first two are lost.
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 2, cols: 80, rows: 24 }, SESSION, None);
        assert_eq!(next(&mut c).await, TermHost::Reattached { shell: "echo".into(), user: "ana".into(), from: 4 });
        assert_eq!(next(&mut c).await, TermHost::Replay(b"23456789".to_vec()));
        send(&mut c, TermClient::Close).await;
        wait_until("a closed shell stays", || shells.is_empty()).await;
    }

    #[tokio::test]
    async fn nobody_back_in_time_ends_it() {
        let shells = Shells::new(Duration::from_millis(200), BACKLOG);
        let (c, _task, id) = start(&shells, false).await;
        // The stream breaks, which starts the grace period.
        let kept = shells.get(id).unwrap();
        drop_link(&shells, id, c).await;
        assert_eq!(shells.len(), 1, "kept for a while");
        wait_until("kept past the grace period", || shells.is_empty()).await;
        assert!(kept.state.lock().unwrap().to_shell.is_none(), "its input closed, so the shell ends");
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 2, cols: 80, rows: 24 }, SESSION, None);
        assert!(matches!(next(&mut c).await, TermHost::Error(_)));
    }

    #[tokio::test]
    async fn only_its_own_session_and_rights() {
        let shells = Shells::new(Duration::from_secs(60), BACKLOG);
        let (c, _task, id) = start(&shells, true).await;
        drop_link(&shells, id, c).await;
        // Another session: as if it did not exist.
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 0, cols: 80, rows: 24 }, [1; 16], None);
        let TermHost::Error(e) = next(&mut c).await else { panic!("another session got it") };
        assert!(e.contains("no longer open"), "{e}");
        // Its own session, now without administrator rights: refused, and still kept.
        let refused = Some("no admin terminal for you");
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 0, cols: 80, rows: 24 }, SESSION, refused);
        assert_eq!(next(&mut c).await, TermHost::Error("no admin terminal for you".into()));
        assert_eq!(shells.len(), 1);
        // With them: back.
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 0, cols: 80, rows: 24 }, SESSION, None);
        assert!(matches!(next(&mut c).await, TermHost::Reattached { from: 0, .. }));
        assert_eq!(next(&mut c).await, TermHost::Replay(b"hi".to_vec()));
        shells.close_session(&SESSION);
        assert!(shells.is_empty());
    }

    #[tokio::test]
    async fn an_exit_while_away_is_told_on_return() {
        let shells = Shells::new(Duration::from_secs(60), BACKLOG);
        let (c, _task, id) = start(&shells, false).await;
        let kept = shells.get(id).unwrap();
        drop_link(&shells, id, c).await;
        kept.send(TermClient::Input(b"bye".to_vec()));
        kept.send(TermClient::Input(b"exit".to_vec()));
        wait_until("the exit was not kept", || kept.state.lock().unwrap().end.is_some()).await;
        let (mut c, _t) = stream(&shells, TermClient::Reattach { id, seen: 2, cols: 80, rows: 24 }, SESSION, None);
        assert!(matches!(next(&mut c).await, TermHost::Reattached { from: 2, .. }));
        assert_eq!(next(&mut c).await, TermHost::Replay(b"bye".to_vec()));
        assert_eq!(next(&mut c).await, TermHost::Exited(3));
        assert!(shells.is_empty());
    }
}
