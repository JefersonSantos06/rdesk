//! The remote terminal's stream to the host's shell, without any drawing: the app draws
//! the screen itself (the desktop's egui widget, the phone app's own view).
//!
//! To a host that keeps shells ([`rdesk_proto::Feature::KeptTerminal`]) a terminal
//! outlives a dropped link: [`open_kept`] follows the session's connections, and when the
//! stream breaks it says [`TermEvent::Reconnecting`], then takes the same shell back on the
//! next connection with the output it missed.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use rdesk_common::t;
use rdesk_common::transport::{Connection, RecvStream, SendStream};
use rdesk_proto::{MAX_SMALL_MSG, StreamOpen, TermClient, TermHost, read_msg, write_msg};
use tokio::sync::{mpsc, watch};

/// What a terminal tells the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermEvent {
    /// The shell runs: which one, and as whom.
    Started {
        shell: String,
        user: String,
    },
    Output(Vec<u8>),
    /// The shell ended (its exit code).
    Exited(u32),
    /// It could not start, or stopped for this reason.
    Error(String),
    /// The link dropped: the shell goes on on the host, and the terminal comes back with the
    /// connection. Keys typed meanwhile are not sent (sizes are, once back).
    Reconnecting,
    /// Back after [`TermEvent::Reconnecting`]: the output missed came as `Output` first;
    /// `lost` bytes of it no longer fit the host's backlog.
    Reattached {
        lost: u64,
    },
}

/// One open terminal: keys and sizes go out on `tx`, what happens comes in on `rx` (which
/// ends when the terminal is over).
pub struct TerminalLink {
    pub tx: mpsc::UnboundedSender<TermClient>,
    pub rx: mpsc::UnboundedReceiver<TermEvent>,
}

/// Input is sent in pieces the host accepts (a big paste becomes several messages).
const INPUT_CHUNK: usize = 32 * 1024;

/// A [`TerminalLink`] handed from the connection to the window (events must be `Clone`).
#[derive(Clone)]
pub struct TermSlot(pub std::sync::Arc<std::sync::Mutex<Option<TerminalLink>>>);

impl std::fmt::Debug for TermSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TermSlot")
    }
}

/// The session's connection while it is up (`None` between connections), with a number
/// that changes with each connection. Kept terminals follow it.
pub type Links = watch::Receiver<Option<(u64, Connection)>>;

/// A number for a new connection in [`Links`].
pub fn next_link() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// Open a terminal on an authenticated connection (`admin`: with administrator rights, on
/// Windows); `wake` runs when something arrives. It ends with the stream.
pub async fn open(
    conn: Connection,
    cols: u16,
    rows: u16,
    admin: bool,
    wake: impl Fn() + Send + 'static,
) -> Result<TerminalLink> {
    let (mut w, r) = conn.open_bi().await?;
    write_msg(&mut w, &StreamOpen::Terminal).await?;
    let start = if admin { TermClient::StartAdmin { cols, rows } } else { TermClient::Start { cols, rows } };
    write_msg(&mut w, &start).await?;
    let (tx, mut out) = mpsc::unbounded_channel::<TermClient>();
    let (inc, rx) = mpsc::unbounded_channel::<TermEvent>();
    tokio::spawn(async move {
        while let Some(m) = out.recv().await {
            if send(&mut w, m).await.is_err() {
                return;
            }
        }
        let _ = w.finish();
    });
    let mut from_host = reader(r);
    tokio::spawn(async move {
        while let Some(Ok(m)) = from_host.recv().await {
            let ended = matches!(m, TermHost::Exited(_) | TermHost::Error(_));
            if let Some(e) = event(m)
                && inc.send(e).is_err()
            {
                return;
            }
            wake();
            if ended {
                return;
            }
        }
        wake();
    });
    Ok(TerminalLink { tx, rx })
}

/// [`open`], to a host that keeps shells: the terminal survives the link dropping, and
/// follows the session to its next connection in `links`.
pub async fn open_kept(
    mut links: Links,
    cols: u16,
    rows: u16,
    admin: bool,
    wake: impl Fn() + Send + 'static,
) -> Result<TerminalLink> {
    let (link, conn) = links.borrow_and_update().clone().ok_or_else(|| anyhow!("not connected"))?;
    let (mut w, r) = conn.open_bi().await?;
    write_msg(&mut w, &StreamOpen::Terminal).await?;
    write_msg(&mut w, &TermClient::StartKept { cols, rows, admin }).await?;
    let (tx, out) = mpsc::unbounded_channel::<TermClient>();
    let (inc, rx) = mpsc::unbounded_channel::<TermEvent>();
    let kept = Kept { id: None, seen: 0, size: (cols, rows), inc, wake: Box::new(wake), out, link, links };
    tokio::spawn(kept.run(w, reader(r)));
    Ok(TerminalLink { tx, rx })
}

/// What the host sent, in order, then how the stream ended (`Err(true)`: it finished
/// cleanly; `Err(false)`: it broke, the link dropped).
type FromHost = mpsc::UnboundedReceiver<Result<TermHost, bool>>;

/// The stream's messages read on their own task (a read is never cut off halfway).
fn reader(mut r: RecvStream) -> FromHost {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let end = loop {
            match read_msg::<_, TermHost>(&mut r, MAX_SMALL_MSG).await {
                Ok(Some(m)) => {
                    if tx.send(Ok(m)).is_err() {
                        return;
                    }
                }
                Ok(None) => break true,
                Err(_) => break false,
            }
        };
        let _ = tx.send(Err(end));
    });
    rx
}

async fn send(w: &mut SendStream, m: TermClient) -> Result<()> {
    match m {
        TermClient::Input(bytes) if bytes.len() > INPUT_CHUNK => {
            for c in bytes.chunks(INPUT_CHUNK) {
                write_msg(w, &TermClient::Input(c.to_vec())).await?;
            }
        }
        m => write_msg(w, &m).await?,
    }
    Ok(())
}

/// What the app hears of a host's message (the protocol's own say nothing).
fn event(m: TermHost) -> Option<TermEvent> {
    Some(match m {
        TermHost::Started { shell, user } => TermEvent::Started { shell, user },
        // A command's errors (`Exec`, which does not come here) are output like the rest.
        TermHost::Output(b) | TermHost::ErrOutput(b) => TermEvent::Output(b),
        // Questions in it were asked long ago: drawn, not answered.
        TermHost::Replay(b) => TermEvent::Output(without_questions(&b)),
        TermHost::Exited(c) => TermEvent::Exited(c),
        TermHost::Error(e) => TermEvent::Error(e),
        TermHost::Kept { .. } | TermHost::Reattached { .. } => return None,
    })
}

/// A kept terminal's task: relays while attached, waits through a dropped link.
struct Kept {
    /// The host's id for the shell, once it said it.
    id: Option<u64>,
    /// Bytes of output received.
    seen: u64,
    size: (u16, u16),
    inc: mpsc::UnboundedSender<TermEvent>,
    wake: Box<dyn Fn() + Send>,
    out: mpsc::UnboundedReceiver<TermClient>,
    /// The connection the current (or last) stream is on.
    link: u64,
    links: Links,
}

/// How an attachment ended.
enum Attach {
    /// The terminal is over (the shell ended, the user closed it, the host let it go).
    Over,
    /// The stream broke.
    Dropped,
}

impl Kept {
    fn tell(&self, e: TermEvent) -> bool {
        let ok = self.inc.send(e).is_ok();
        (self.wake)();
        ok
    }

    async fn run(mut self, mut w: SendStream, mut r: FromHost) {
        loop {
            if let Attach::Over = self.attached(&mut w, &mut r).await {
                (self.wake)();
                return;
            }
            let Some(id) = self.id else {
                // It never got as far as being kept.
                self.tell(TermEvent::Error(t!("Disconnected", "Desconectado").into()));
                return;
            };
            self.tell(TermEvent::Reconnecting);
            match self.reattach(id).await {
                Some((w2, r2)) => (w, r) = (w2, r2),
                None => return,
            }
        }
    }

    /// Relay keys and sizes out, output in, until the terminal ends or the stream breaks.
    async fn attached(&mut self, w: &mut SendStream, r: &mut FromHost) -> Attach {
        loop {
            tokio::select! {
                m = self.out.recv() => match m {
                    Some(m) => {
                        if let TermClient::Resize { cols, rows } = m {
                            self.size = (cols, rows);
                        }
                        if send(w, m).await.is_err() {
                            return Attach::Dropped;
                        }
                    }
                    // The user closed it: its shell ends now.
                    None => {
                        let _ = write_msg(w, &TermClient::Close).await;
                        let _ = w.finish();
                        return Attach::Over;
                    }
                },
                m = r.recv() => match m {
                    Some(Ok(m)) => {
                        match &m {
                            TermHost::Kept { id } => self.id = Some(*id),
                            TermHost::Output(b) | TermHost::Replay(b) => self.seen += b.len() as u64,
                            _ => {}
                        }
                        let ended = matches!(m, TermHost::Exited(_) | TermHost::Error(_));
                        if let Some(e) = event(m)
                            && !self.tell(e)
                        {
                            return Attach::Over;
                        }
                        if ended {
                            return Attach::Over;
                        }
                    }
                    // Finished by the host: it let the shell go.
                    Some(Err(true)) => return Attach::Over,
                    Some(Err(false)) | None => return Attach::Dropped,
                },
            }
        }
    }

    /// Wait for a connection to take shell `id` back on; `None` when the terminal is over
    /// meanwhile (the session ended, the host no longer has it, the user closed it).
    async fn reattach(&mut self, id: u64) -> Option<(SendStream, FromHost)> {
        let mut closed = false;
        // The connection may still be up (only this stream broke): try it again once.
        let mut same_try = true;
        loop {
            let alive = same_try
                && self.links.borrow().as_ref().is_some_and(|(l, c)| *l == self.link && c.close_reason().is_none());
            let pause = tokio::time::sleep(Duration::from_secs(2));
            tokio::pin!(pause);
            loop {
                tokio::select! {
                    changed = self.links.changed() => {
                        if changed.is_err() {
                            // The session is over.
                            return None;
                        }
                        break;
                    }
                    _ = &mut pause, if alive => {
                        same_try = false;
                        break;
                    }
                    m = self.out.recv(), if !closed => self.held(m, &mut closed),
                }
            }
            let Some((link, conn)) = self.links.borrow_and_update().clone() else { continue };
            if link == self.link && conn.close_reason().is_some() {
                continue;
            }
            if link != self.link {
                self.link = link;
                same_try = true;
            }
            let attempt = tokio::time::timeout(REATTACH_WAIT, try_reattach(conn, id, self.seen, self.size));
            tokio::pin!(attempt);
            let tried = loop {
                tokio::select! {
                    r = &mut attempt => break r,
                    m = self.out.recv(), if !closed => self.held(m, &mut closed),
                }
            };
            match tried {
                Ok(Ok(Ok((mut w, r, from)))) => {
                    let lost = from.saturating_sub(self.seen);
                    self.seen = self.seen.max(from);
                    if closed {
                        let _ = write_msg(&mut w, &TermClient::Close).await;
                        let _ = w.finish();
                        return None;
                    }
                    self.tell(TermEvent::Reattached { lost });
                    return Some((w, r));
                }
                // The host said no (it is gone, or no longer allowed).
                Ok(Ok(Err(why))) => {
                    self.tell(TermEvent::Error(why));
                    return None;
                }
                Ok(Err(e)) => tracing::debug!("terminal: reattaching: {e:#}"),
                Err(_) => tracing::debug!("terminal: reattaching took too long"),
            }
        }
    }

    /// What the app sends while the link is down: the size is kept for the reattach, keys
    /// are dropped (the app says they are not sent).
    fn held(&mut self, m: Option<TermClient>, closed: &mut bool) {
        match m {
            Some(TermClient::Resize { cols, rows }) => self.size = (cols, rows),
            Some(_) => {}
            None => *closed = true,
        }
    }
}

/// How long one try at reattaching may take.
const REATTACH_WAIT: Duration = Duration::from_secs(10);

/// One try at taking shell `id` back on `conn`: the stream, and where the replayed output
/// starts; `Ok(Err(why))` when the host refused.
async fn try_reattach(
    conn: Connection,
    id: u64,
    seen: u64,
    (cols, rows): (u16, u16),
) -> Result<Result<(SendStream, FromHost, u64), String>> {
    let (mut w, r) = conn.open_bi().await?;
    write_msg(&mut w, &StreamOpen::Terminal).await?;
    write_msg(&mut w, &TermClient::Reattach { id, seen, cols, rows }).await?;
    let mut r = reader(r);
    match r.recv().await {
        Some(Ok(TermHost::Reattached { from, .. })) => Ok(Ok((w, r, from))),
        Some(Ok(TermHost::Error(e))) => Ok(Err(e)),
        Some(Ok(m)) => Err(anyhow!("unexpected {m:?}")),
        Some(Err(_)) | None => Err(anyhow!("the stream ended")),
    }
}

/// The questions [`answers`] answers.
const QUESTIONS: [&[u8]; 4] = [b"\x1b[6n", b"\x1b[5n", b"\x1b[0c", b"\x1b[c"];

/// `output` without the questions in it (output replayed after a reconnect: answering now
/// would type the answers into whatever runs).
pub fn without_questions(output: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(output.len());
    let mut i = 0;
    'next: while i < output.len() {
        for q in QUESTIONS {
            if output[i..].starts_with(q) {
                i += q.len();
                continue 'next;
            }
        }
        out.push(output[i]);
        i += 1;
    }
    out
}

/// What a terminal answers to the questions programs print: where the cursor is
/// (`ESC[6n`, which Windows' ConPTY asks before anything else), its status (`ESC[5n`) and
/// what kind of terminal it is (`ESC[c`).
pub fn answers(output: &[u8], cursor: (u16, u16)) -> Vec<u8> {
    let mut out = Vec::new();
    let count = |q: &[u8]| output.windows(q.len()).filter(|w| *w == q).count();
    for _ in 0..count(b"\x1b[6n") {
        out.extend_from_slice(format!("\x1b[{};{}R", cursor.0 + 1, cursor.1 + 1).as_bytes());
    }
    for _ in 0..count(b"\x1b[5n") {
        out.extend_from_slice(b"\x1b[0n");
    }
    for _ in 0..(count(b"\x1b[c") + count(b"\x1b[0c")) {
        out.extend_from_slice(b"\x1b[?1;2c");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replayed_questions_go_unanswered() {
        let replay = b"ab\x1b[6ncd\x1b[c\x1b[0c\x1b[5n\x1b[31mred";
        let clean = without_questions(replay);
        assert_eq!(clean, b"abcd\x1b[31mred");
        assert!(answers(&clean, (0, 0)).is_empty());
    }
}
