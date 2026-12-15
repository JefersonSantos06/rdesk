# A sessão mais nova assume, com aviso — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A new session from anyone takes a computer over from the session already there (instead of being refused as busy), and the replaced session is told who took over; an AI agent still never takes a person's place.

**Architecture:** The host's single-session slot (`current` in `crates/host/src/server.rs`) stays; only the admission rule changes, extracted into a pure function. The replaced session is closed with the existing `close::REPLACED` code, whose reason now carries the newcomer's label in a small, parseable form defined next to the close codes in `rdesk-common`. The client (`rdesk-core`, shared by the app, the CLI and the phone app) turns that reason into the user-facing notice.

**Tech Stack:** Rust 2024 workspace, iroh/quinn QUIC close codes, tokio tests.

**Spec:** `docs/superpowers/specs/2026-12-15-sessao-mais-nova-assume-design.md`

## Global Constraints

- Every user-facing string goes through `t!`/`tf!` with English first, then Brazilian Portuguese, like the surrounding code.
- An AI agent never takes a person's place: it is refused with `close::BUSY` as today. A person takes the agent's place.
- The consent prompt to the person at the computer runs before anything is replaced (a refused newcomer drops no one).
- A replaced session does not reconnect by itself (`End::Fatal`, as today).
- Hosts from before this change keep the old rule; a new client talking to one shows today's generic text.
- Commits: no `Co-Authored-By` trailer; they are signed through 1Password SSH (if signing fails, ask the user to unlock it, never bypass).
- Repo gotchas: edit files with the editor tools (Python edits introduced CRLF before); if `rdesk-proto` changes seem ignored, `touch` it.

## Review Focus

1. A newcomer the person at the computer declines must leave the current session untouched — the admission check, the consent prompt and the replacement must stay in that order in `Server` (code-order check in Task 2's review; the consent prompt needs a UI and has no automated test).
2. A long or non-ASCII label (a name with accents, an agent name) in the close reason must not panic or split a UTF-8 character — Task 1 test `taken_over_reason_truncates_on_a_char_boundary`.
3. An older host's reason (`"replaced by a newer session"`) must give the generic text, not "replaced by a newer session took over" — Task 1 test `old_hosts_reason_names_nobody` and Task 3 test `replaced_without_a_name_is_generic`.
4. The same agent reconnecting (its old link half-dead) must still replace itself rather than be refused as busy — Task 2 test `same_agent_replaces_itself`.
5. A session that logged in without the server (password or key: `user: None`) counts as a person: an agent is refused, a person takes over — Task 2 tests `agent_never_takes_a_local_login` and `anyone_takes_over_a_local_login`.

---

### Task 1: Who took over, in the close reason

**Files:**
- Modify: `crates/common/src/transport.rs` (next to `pub mod close`; tests in the existing `#[cfg(test)]` module at the end)

**Interfaces:**
- Produces:
  - `pub fn taken_over_reason(who: &str) -> Vec<u8>` — the bytes to pass to `conn.close(close::REPLACED, …)`: `b"by "` followed by `who`, cut to at most `TAKEN_OVER_MAX` (200) bytes in total on a UTF-8 character boundary.
  - `pub fn taken_over_by(reason: &[u8]) -> Option<String>` — the name back from a `REPLACED` reason; `None` when the reason does not start with `b"by "`, the name is empty, or it is not UTF-8.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn taken_over_reason_round_trips() {
    let r = taken_over_reason("Ana <ana@example.com>");
    assert_eq!(taken_over_by(&r).as_deref(), Some("Ana <ana@example.com>"));
}

#[test]
fn taken_over_reason_truncates_on_a_char_boundary() {
    let who = "é".repeat(150); // 300 bytes
    let r = taken_over_reason(&who);
    assert!(r.len() <= 200);
    let back = taken_over_by(&r).unwrap();
    assert!(who.starts_with(&back) && !back.is_empty());
}

#[test]
fn old_hosts_reason_names_nobody() {
    assert_eq!(taken_over_by(b"replaced by a newer session"), None);
    assert_eq!(taken_over_by(b""), None);
    assert_eq!(taken_over_by(b"by "), None);
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-common --lib transport::tests::taken_over`
Expected: compile error, `taken_over_reason` not found.

- [ ] **Step 3: Implement `taken_over_reason` and `taken_over_by` (and `const TAKEN_OVER_MAX: usize = 200`) in `crates/common/src/transport.rs`**

Cut the name with `str::floor_char_boundary(TAKEN_OVER_MAX - 3)` (stable on the repo's Rust 1.96).

- [ ] **Step 4: Run them and see them pass**

Run: `cargo test -p rdesk-common --lib transport::tests::taken_over`
Expected: 3 passed.

- [ ] **Step 5: Commit**

```bash
git add crates/common/src/transport.rs
git commit -m "A replaced session's close reason can say who took over"
```

### Task 2: The host lets the newer session take over

**Files:**
- Modify: `crates/host/src/server.rs` (the "One session at a time" block around the `close::BUSY` check, and the replacement under `let mut cur = self.current.lock().await;`; add a `#[cfg(test)] mod tests` at the end)
- Modify: `crates/host/tests/server_access.rs`
- Modify: `README.md` (the "Uma sessão por vez" bullet under security, line ~277)

**Interfaces:**
- Consumes: `transport::taken_over_reason(who: &str) -> Vec<u8>` and `transport::taken_over_by(reason: &[u8]) -> Option<String>` (Task 1).
- Produces: `fn may_take_over(old: Option<&TicketUser>, new: Option<&TicketUser>) -> bool` in `server.rs` (private; `None` = a login without the server, which counts as a person).

The rule `may_take_over` encodes: `false` only when `new` is an AI agent (`agent.is_some()`) and `old` is a person (`None`, or `Some` with `agent.is_none()`); otherwise `true` — including an agent replacing an agent of the same identity or another one.

- [ ] **Step 1: Write the failing unit tests** (build `TicketUser` values with a helper `fn user(id: i64, agent: Option<i64>) -> TicketUser`)

```rust
#[test]
fn a_person_takes_over_from_another_person() {
    assert!(may_take_over(Some(&user(1, None)), Some(&user(2, None))));
}
#[test]
fn a_person_takes_over_from_an_agent() {
    assert!(may_take_over(Some(&user(1, Some(7))), Some(&user(2, None))));
}
#[test]
fn an_agent_never_takes_a_person() {
    assert!(!may_take_over(Some(&user(1, None)), Some(&user(1, Some(7)))));
    assert!(!may_take_over(Some(&user(1, None)), Some(&user(2, Some(8)))));
}
#[test]
fn same_agent_replaces_itself() {
    assert!(may_take_over(Some(&user(1, Some(7))), Some(&user(1, Some(7)))));
}
#[test]
fn agent_never_takes_a_local_login() {
    assert!(!may_take_over(None, Some(&user(1, Some(7)))));
}
#[test]
fn anyone_takes_over_a_local_login() {
    assert!(may_take_over(None, Some(&user(1, None))));
    assert!(may_take_over(None, None));
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-host --lib server::tests`
Expected: compile error, `may_take_over` not found.

- [ ] **Step 3: Implement `may_take_over` and use it in the admission check**

The busy check refuses (same event text and `close::BUSY` reason as today) only when the old session is alive and `!may_take_over(old.user.as_ref(), authed.user.as_ref())`. Update the comment above it to the new rule.

- [ ] **Step 4: Close the replaced session with who took over, and log it**

In the replacement: `old.conn.close(close::REPLACED, &transport::taken_over_reason(&who))`. When the old session was alive and is not this same session coming back (`old.session_id != authed.session_id`), also `self.reporter.event(tf!("{who} took over from {label}", "{who} assumiu no lugar de {label}"), false)`, with `label` built as in the busy branch (`old.user` label, or `t!("someone", "alguém")`).

- [ ] **Step 5: Run the unit tests and see them pass**

Run: `cargo test -p rdesk-host --lib server::tests`
Expected: 6 passed.

- [ ] **Step 6: Add the end-to-end check to `server_access.rs`**

Right after Ana gives Bia `ShareRole::Control` again (just before `server.stop()` for the key rotation): Bia logs in and stays connected (`c_bia`, as in the "Removed from the server" block); Ana, on her own endpoint (`transport::bind` with `NetworkConfig { relay: Some(relay.clone()), token: Some(ana_token.clone()) }`) and her own ticket, logs in; then

```rust
let reason = tokio::time::timeout(Duration::from_secs(15), c_bia.conn.closed()).await.expect("Bia not replaced");
match reason {
    ConnectionError::ApplicationClosed(a) => {
        assert_eq!(a.error_code, close::REPLACED);
        assert_eq!(transport::taken_over_by(&a.reason).as_deref(), Some("ana@example.com"));
    }
    other => panic!("unexpected close: {other:?}"),
}
```

Close Ana's connection and endpoint before going on. (`ana_token` is moved into `Api::new` today: clone it there.)

- [ ] **Step 7: Run the integration test**

Run: `cargo test -p rdesk-host --test server_access`
Expected: 1 passed.

- [ ] **Step 8: Update the README bullet**

Replace the "Uma sessão por vez" sentence about refusing with: a new session from anyone takes over and the previous one is told who took over; an AI agent never takes a person's place (a person takes the agent's place); logins without the server count as a person.

- [ ] **Step 9: Commit**

```bash
git add crates/host/src/server.rs crates/host/tests/server_access.rs README.md
git commit -m "A newer session takes a computer over from whoever is connected, telling them who did; an AI agent still never takes a person's place"
```

### Task 3: The replaced session says who took over

**Files:**
- Modify: `crates/core/src/conn.rs` (`session_end`, the `close::REPLACED` arm; tests in the existing `#[cfg(test)]` module)
- Modify: `docs/guia/10-problemas.md` (the "…a sessão caiu com "outro cliente conectou"" entry)

**Interfaces:**
- Consumes: `rdesk_common::transport::taken_over_by(reason: &[u8]) -> Option<String>` (Task 1).
- Produces: `fn replaced_message(reason: &[u8]) -> String` in `conn.rs`, used by the `REPLACED` arm as `End::Fatal(replaced_message(&a.reason))`.

Exact copy: with a name, `tf!("{who} took over this computer; this session was closed.", "{who} assumiu este computador; esta sessão foi fechada.")`; without one, today's text unchanged.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn replaced_names_who_took_over() {
    let m = replaced_message(&rdesk_common::transport::taken_over_reason("ana@example.com"));
    assert!(m.contains("ana@example.com"), "{m}");
}
#[test]
fn replaced_without_a_name_is_generic() {
    let m = replaced_message(b"replaced by a newer session");
    assert!(!m.contains("replaced by a newer session"), "{m}");
    assert!(m.contains("rdesk"), "{m}"); // today's "Another rdesk client connected…" text
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-core --lib conn::tests::replaced`
Expected: compile error, `replaced_message` not found.

- [ ] **Step 3: Implement `replaced_message` and use it in `session_end`**

- [ ] **Step 4: Run them and see them pass**

Run: `cargo test -p rdesk-core --lib conn::tests::replaced`
Expected: 2 passed.

- [ ] **Step 5: Update the troubleshooting entry**

Title it after the new notice ("…a sessão caiu com "Fulano assumiu este computador""): someone (or you, from elsewhere) connected after you and took the computer over; an AI agent never does this to a person.

- [ ] **Step 6: Run the whole workspace check**

Run: `cargo test --workspace` (run it in the background; it takes a while) and `cargo clippy --workspace --all-targets`
Expected: all tests pass; no new clippy warnings.

- [ ] **Step 7: Commit**

```bash
git add crates/core/src/conn.rs docs/guia/10-problemas.md
git commit -m "A session that was taken over says who took it, in the app, the command line and the phone app"
```
