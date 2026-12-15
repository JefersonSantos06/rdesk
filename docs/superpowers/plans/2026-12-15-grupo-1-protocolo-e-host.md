# Teclado e mouse compartilhados — Plano 1: protocolo e host

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A host accepts keyboard-and-mouse *group sessions* alongside its one normal session and each other, keeps each session's held keys apart, tells a group session when its pointer pushes against a screen edge, and places the pointer where a group session says it enters; the client can open such a session and use those messages.

**Architecture:** Group sessions connect with their own ALPN (`rdesk-group/1`), so the host knows what they are at accept time, before the one-session slot is consulted; they live in a separate list in `Server`. The input thread's held keys and buttons become per owner (one owner per session). `State::move_by` reports a clamp against the screens as an edge push on a broadcast channel; the session forwards pushes of its own owner as `ExtHost::EdgePush`. The client opens a group session with `ConnectOpts::group`.

**Tech Stack:** Rust 2024, iroh 1.5 (`Connection::alpn() -> &[u8]`, `Builder::alpns`), postcard framing (variants appended only), tokio.

**Spec:** `docs/superpowers/specs/2026-12-15-teclado-mouse-compartilhado-design.md`

**This is plan 1 of 4.** The spec is split into plans that each ship testable software:
1. **Protocolo e host** (this plan): group sessions on the host, per-session input, edges, entry; client support in `rdesk-core`.
2. **Coordenador do grupo no app**: the group's state in the desktop app (arrangement geometry, who leads, crossing between computers, joining and leaving, automatic rejoin, Parar), with a fake capture source; the arrangement panel, the tray entry and the join notice from host to app.
3. **Captura no Windows e no Mac**: low-level hooks (Windows) and `CGEventTap` (macOS) feeding the coordinator, telling physical from injected input, Secure Input, Mac permissions. Covers use cases 1 and 2.
4. **Captura no Linux**: X11 (XInput2) and the Wayland *InputCapture* portal; estimated return on Wayland receivers.

## Global Constraints

- User-facing strings through `t!`/`tf!`, English first, then Brazilian Portuguese.
- Protocol compatibility: new enum variants only appended; the host lists a feature only to clients whose `ExtClient::Hello { rev }` knows it; the client sends a message only when its feature was listed (`extensions()` gate in `crates/core/src/conn.rs`). `EXT_REV` goes from 10 to 11.
- A group session never takes the normal session's slot, never replaces it, and is never replaced by it.
- Group sessions need the keyboard-and-mouse permission (`Perm::Input`); they get no picture, sound, black screen, local input blocking, power, lock or terminals: the host lists none of those features to them and ignores those messages from them.
- A computer where an AI agent holds the normal session refuses group sessions (`close::BUSY`, reason "an AI agent is working here" / "um agente de IA está trabalhando aqui"); an agent taking the normal slot closes every group session with `close::KICKED`, reason `b"agent"`.
- The consent prompt to the person at the computer applies to group sessions as to any other (not for a resume).
- Nothing a session releases (its own `ReleaseAll`, its end) releases a key or button another session holds.
- Commits: no `Co-Authored-By` trailer; signed through 1Password SSH (if signing fails, ask the user to unlock it, never bypass). Edit with the editor tools (Python edits brought CRLF before); `touch crates/proto/src/lib.rs` if proto changes seem ignored.

## Review Focus

1. A group session's end while the person at the computer holds a key through the normal session must not release that key — Task 2 test `release_all_of_one_owner_keeps_the_others_keys`.
2. A pointer pushed diagonally into a corner reports one side, the axis it overshot most — Task 3 test `corner_push_reports_the_larger_overshoot`.
3. A host whose system moves the pointer itself (Wayland: `mouse_rel` returns `true`) must not invent edge pushes, and says its edges are not exact — Task 3 test `systems_that_move_by_themselves_report_no_edges`.
4. A group session from the same client endpoint reconnecting replaces its own previous group session instead of piling up a second one — Task 5 test `a_group_session_reconnecting_replaces_itself`.
5. Revoking access (sync), *Disconnect* at the computer and host shutdown must close group sessions too, not only the normal one — Task 5 test `disconnect_ends_group_sessions_too`.

---

### Task 1: Protocol messages

**Files:**
- Modify: `crates/proto/src/lib.rs` (next to `pub const ALPN`), `crates/proto/src/msg.rs` (`Feature`, `ExtClient`, `ExtHost`, `EXT_REV` and its history comment)
- Test: `crates/proto/src/tests.rs`

**Interfaces:**
- Produces:
  - `pub const ALPN_GROUP: &[u8] = b"rdesk-group/1";`
  - `Feature::Group` (appended; listed only to group sessions, rev ≥ 11)
  - `pub enum Side { Left, Right, Top, Bottom }` (serde, `Copy`, `Eq`)
  - `pub struct ScreenRect { pub x: i32, pub y: i32, pub w: u32, pub h: u32 }` (serde, `Copy`, `Eq`)
  - `ExtClient::EnterAt { x: i32, y: i32 }` — put the pointer here (host input coordinates)
  - `ExtHost::Screens { rects: Vec<ScreenRect>, exact: bool }` — the host's screens in input coordinates; `exact: false` when the system moves the pointer itself and edges are not reported
  - `ExtHost::EdgePush { side: Side, x: i32, y: i32 }` — this session's pointer pushed past `side` at the clamped point `(x, y)`
  - `EXT_REV = 11`

- [ ] **Step 1: Write the failing tests** — round trips, and that the new variants come after the old ones (pattern: `relative_moves_come_after_the_older_events`, which decodes with an older enum copy):

```rust
#[test]
fn group_messages_round_trip() {
    let m = ExtHost::EdgePush { side: Side::Right, x: 1919, y: 540 };
    assert_eq!(decode::<ExtHost>(&encode(&m).unwrap()).unwrap(), m);
    let m = ExtHost::Screens { rects: vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }], exact: true };
    assert_eq!(decode::<ExtHost>(&encode(&m).unwrap()).unwrap(), m);
    let m = ExtClient::EnterAt { x: 0, y: 300 };
    assert_eq!(decode::<ExtClient>(&encode(&m).unwrap()).unwrap(), m);
}

#[test]
fn group_variants_come_after_the_older_ones() {
    // An ExtClient/ExtHost/Feature written before rev 11 still decodes to the same variant.
    assert_eq!(decode::<Feature>(&encode(&Feature::AllowAgents).unwrap()).unwrap(), Feature::AllowAgents);
    assert!(Feature::Group as u32 > Feature::AllowAgents as u32);
    assert_eq!(EXT_REV, 11);
}
```

(Use the encode/decode helpers the module already uses; if `Feature` is not `as u32`-castable, compare the postcard tag byte instead.)

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-proto group_`
Expected: compile errors for `Side`, `ScreenRect`, `EdgePush`, `EnterAt`, `Feature::Group`.

- [ ] **Step 3: Add the items above** with doc comments in the style of the neighbours, and the rev-11 line in the `EXT_REV` history comment ("11: group sessions: screens, edge pushes, entering at a point").

- [ ] **Step 4: Fix every exhaustive match the new variants break** — the client's `extensions()` (map `ExtHost::Screens`/`EdgePush` to new `UiEvent`s in Task 7; for now `_ => {}` is not allowed: add the arms as `UiEvent::GroupScreens { .. }` / `UiEvent::EdgePush { .. }`, defined in Task 7 — so do Task 7's `UiEvent` additions here) and the send gate (`ExtClient::EnterAt` gated on `Feature::Group`); the host's ext handler ignores `EnterAt` until Task 6.

- [ ] **Step 5: Run the proto tests and the workspace build**

Run: `cargo test -p rdesk-proto` then `cargo build --workspace`
Expected: all pass; builds.

- [ ] **Step 6: Commit**

```bash
git add crates/proto crates/core/src/conn.rs crates/host/src/session.rs
git commit -m "Protocol for keyboard-and-mouse groups: a connection of its own, the host's screens, edge pushes and entering at a point"
```

### Task 2: Held keys and buttons per session

**Files:**
- Modify: `crates/host/src/input.rs` (`InputCmd`, `State`, `Injector`, `release_all`, unit tests)
- Modify: `crates/host/src/session.rs` (callers of `Injector::event` / `InputCmd::Event`)

**Interfaces:**
- Produces:
  - `pub type Owner = u64;` and `pub const NORMAL: Owner = 0;` in `input.rs` (the normal session, the phone, everything that exists today)
  - `InputCmd::Event(Owner, InputEvent)` (was `Event(InputEvent)`)
  - `Injector::event_from(&self, owner: Owner, ev: InputEvent)`; `Injector::event(ev)` stays and means `event_from(NORMAL, ev)`
  - `State` keeps `held: BTreeMap<Owner, Held>` with `struct Held { keys: BTreeSet<Key>, buttons: Vec<MouseButton> }` in place of `keys` and `buttons`. A key or button goes down on the backend when the first owner presses it and up when the last owner holding it lets go.
  - `ReleaseAll` from an owner releases only what that owner holds (non-modifiers first, then modifiers, then buttons — today's order); the thread's exit releases everything.

- [ ] **Step 1: Write the failing tests** (with the existing recording backend `Rec`):

```rust
#[test]
fn release_all_of_one_owner_keeps_the_others_keys() {
    // NORMAL holds Shift; group owner 5 holds A; 5's ReleaseAll lets A go, not Shift.
    // assert log == ["key ShiftLeft true", "key A true", "key A false"]
}
#[test]
fn a_key_two_owners_hold_goes_up_when_both_let_go() {
    // 1 and 2 press ControlLeft: one "down"; 1 releases: nothing; 2 releases: one "up".
}
#[test]
fn buttons_are_kept_per_owner_too() {
    // NORMAL holds Left button; owner 5 ReleaseAll: Left stays down.
}
```

Assert on the exact `Rec` log lines, as the neighbouring tests do.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-host --lib input::tests::`
Expected: compile errors (`InputCmd::Event` takes one field).

- [ ] **Step 3: Implement** the per-owner `held` map, `event_from`, and the owner-scoped `release_all(owner)`; keep `ctrl_alt()` and `match_lock` working on the union of all owners' keys.

- [ ] **Step 4: Run all input tests and the host tests**

Run: `cargo test -p rdesk-host --lib input::` then `cargo test -p rdesk-host`
Expected: all pass (the existing tests now go through `NORMAL`).

- [ ] **Step 5: Commit**

```bash
git add crates/host/src/input.rs crates/host/src/session.rs
git commit -m "The keys and buttons each session holds are kept apart: one session letting go never releases another's"
```

### Task 3: Edge pushes and entering at a point

**Files:**
- Modify: `crates/host/src/input.rs` (`move_by`, `keep_on_screens` callers, `Backend`, `Injector`, `InputCmd`, unit tests)
- Modify: `crates/host/src/wayland.rs` (`moves_itself`)

**Interfaces:**
- Consumes: `Owner` (Task 2), `rdesk_proto::Side` (Task 1).
- Produces:
  - `pub struct EdgePush { pub owner: Owner, pub side: Side, pub x: i32, pub y: i32 }` (`Clone`, `Debug`, `PartialEq`)
  - `Injector::subscribe_edges(&self) -> broadcast::Receiver<EdgePush>`
  - `InputCmd::EnterAt(Owner, i32, i32)` and `Injector::enter_at(&self, owner: Owner, x: i32, y: i32)`: puts the pointer at the point, kept on the screens (`keep_on_screens(&screens, p, p)`), and records it in `moved_to`
  - `Backend::moves_itself(&self) -> bool { false }` (default); `true` for the Wayland backend (and `Retrying` delegates)
  - `InputCmd::Exact(oneshot::Sender<bool>)` and `pub async fn Injector::edges_exact(&self) -> bool` = `!moves_itself()`
  - `pub fn pushed_side(want: (i32, i32), got: (i32, i32)) -> Option<Side>`: `None` when equal; otherwise the side of the axis with the larger overshoot (`want.0 < got.0` → `Left`, `>` → `Right`, `want.1 < got.1` → `Top`, `>` → `Bottom`; ties go to the horizontal axis)

`move_by` (owner-aware now: `InputCmd::Event(owner, MouseMoveBy)`): after `keep_on_screens`, when `pushed_side(from + d, to)` is `Some(side)`, send `EdgePush { owner, side, x: to.0, y: to.1 }` (a `send` error — no subscriber — is ignored). Nothing is sent when `mouse_rel` handled the move.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn pushing_past_the_right_edge_reports_it() {
    // one screen 0,0 1920x1080; pointer at (1910, 500) (moved_to); owner 5 MouseMoveBy { dx: 30, dy: 0 }
    // → mouse at (1919, 500) and one EdgePush { owner: 5, side: Right, x: 1919, y: 500 }
}
#[test]
fn moving_inside_the_screens_reports_nothing() { /* dx 5 from the middle: no EdgePush */ }
#[test]
fn crossing_between_two_screens_of_this_computer_is_not_an_edge() {
    // screens 0..1920 and 1920..3840 side by side; from (1915, 500) by +10: no EdgePush
}
#[test]
fn corner_push_reports_the_larger_overshoot() {
    assert_eq!(pushed_side((1925, -40), (1919, 0)), Some(Side::Top));
    assert_eq!(pushed_side((1960, -5), (1919, 0)), Some(Side::Right));
}
#[test]
fn systems_that_move_by_themselves_report_no_edges() {
    // with the `Relative` backend (mouse_rel → true, moves_itself → true): no EdgePush; edges_exact false
}
#[test]
fn entering_at_a_point_puts_the_pointer_there_kept_on_the_screens() {
    // EnterAt(5, 0, 300) → "move 0 300"; EnterAt(5, -50, 300) → "move 0 300"
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-host --lib input::tests::`
Expected: compile errors for `EdgePush`, `pushed_side`, `EnterAt`.

- [ ] **Step 3: Implement** the items above; the edge channel lives in `Injector` next to `problems` and is handed to `State`.

- [ ] **Step 4: Run the input tests**

Run: `cargo test -p rdesk-host --lib input::`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/host/src/input.rs crates/host/src/wayland.rs
git commit -m "The host tells which session pushed its pointer past a screen edge, and can put the pointer where a session enters"
```

### Task 4: A connection of its own for group sessions

**Files:**
- Modify: `crates/common/src/transport.rs` (host `bind`: `alpns`; `connect`: which ALPN)
- Test: `crates/common/src/transport.rs` tests

**Interfaces:**
- Consumes: `rdesk_proto::ALPN_GROUP` (Task 1).
- Produces:
  - host endpoints accept `vec![ALPN.to_vec(), ALPN_GROUP.to_vec()]`
  - `pub async fn connect_with(endpoint: &Endpoint, host: EndpointId, direct: Option<…same as connect…>, net: &NetworkConfig, timeout: Duration, alpn: &[u8]) -> Result<Connected>`; `connect(...)` stays as `connect_with(..., ALPN)`. (Match `connect`'s current parameter list exactly; only `alpn` is added.)
  - `pub const GROUP_UNSUPPORTED: &str = "too old for keyboard-and-mouse groups";` — `connect_with` with `ALPN_GROUP` maps the TLS "no application protocol" refusal of a host that does not offer it to an error starting with this text.

- [ ] **Step 1: Write the failing tests**

```rust
#[tokio::test]
async fn a_host_accepts_both_protocols() {
    // host = bind(.., Role::Host); accept loop returns conn.alpn(); client connect_with(.., ALPN) → b"rdesk/1",
    // connect_with(.., ALPN_GROUP) → b"rdesk-group/1"
}
#[tokio::test]
async fn an_old_host_refuses_a_group_connection_clearly() {
    // a host endpoint built with alpns [ALPN] only; connect_with(.., ALPN_GROUP) errors; its text starts with GROUP_UNSUPPORTED
}
```

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-common --lib transport::tests::` 
Expected: compile error, `connect_with` not found.

- [ ] **Step 3: Implement** `connect_with` and the host's two ALPNs; find the refusal's shape by running the second test once and matching on the error iroh returns for an ALPN mismatch (record it in a comment).

- [ ] **Step 4: Run the transport tests**

Run: `cargo test -p rdesk-common --lib transport::`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/common/src/transport.rs
git commit -m "Hosts accept a second kind of connection, for keyboard-and-mouse groups; an older host refuses it with a clear error"
```

### Task 5: Group sessions beside the normal one

**Files:**
- Modify: `crates/host/src/server.rs` (`Server`, `handle`, `enforce_revocations`, `Ctl::Disconnect`, shutdown)
- Modify: `crates/host/src/control.rs` (`HostStatus`: `group: Vec<SessionInfo>`; `Reporter` setters)
- Modify: `crates/host/src/session.rs` (`run` takes the session kind)
- Test: `crates/client/tests/group.rs` (new; one test binary, its own `RDESK_CONFIG_DIR`, built like `crates/client/tests/input_only.rs::connect`)

**Interfaces:**
- Consumes: `Owner` (Task 2), `transport::connect_with` + `ALPN_GROUP` (Tasks 1, 4).
- Produces:
  - `pub enum Kind { Normal, Group(Owner) }` in `session.rs`; `session::run(conn, ctrl_w, ctrl_r, auth, shared, monitors, kind: Kind)`
  - In `Server`: `group: Mutex<Vec<Member>>` with `struct Member { conn: Connection, session_id: SessionId, task: JoinHandle<()>, user: Option<TicketUser>, endpoint: [u8; 32], owner: Owner }`, and an `AtomicU64` handing out owners starting at 1
  - `HostStatus.group: Vec<SessionInfo>` (`#[serde(default)]`), set by `Reporter::group(Vec<SessionInfo>)`

Rules in `handle` when `conn.alpn() == ALPN_GROUP` (after authentication, as for any session):
- refuse with `close::BUSY` (Global Constraints text) when the normal slot holds a live AI agent session;
- refuse with `close::DENIED`, reason `b"no keyboard and mouse"`, without `Perm::Input`;
- the consent prompt as for a normal session (not for a resume);
- a live member with the same client endpoint is closed with `close::REPLACED` (`transport::taken_over_reason(&who)`) and removed first; any other member, and the normal slot, are left alone;
- the member is added, `Reporter::group` updated; on its end it is removed and `Reporter::group` updated.

The Windows notice bar (it reads `reporter.snapshot().session`, server.rs ~254) also shows the group: `tf!("Keyboard-and-mouse group: {names}", "Grupo de teclado e mouse: {names}")` with the members' labels, beside or instead of the normal session (no automated test: UI; check it by hand on Windows).

Elsewhere: an AI agent session taking the normal slot closes every member with `close::KICKED` / `b"agent"`; `enforce_revocations` applies to members exactly as to the normal session; `Ctl::Disconnect` and shutdown close members too; `in_session()` stays about the normal slot (members do not hold off updates — note it in the doc comment).

- [ ] **Step 1: Write the failing integration tests** in `crates/client/tests/group.rs` — one `#[tokio::test]` per behaviour is not possible in one binary with a global `RDESK_CONFIG_DIR` and one host; write a single test `group_sessions_live_beside_the_normal_one` with commented phases, plus the two named ones as phases inside it:
  - a normal session (password) and two group sessions (password, `ALPN_GROUP`, two client endpoints) all stay connected for 2 s (none closed);
  - `a_group_session_reconnecting_replaces_itself`: a second group connection from the first group endpoint → the first is closed with `REPLACED`; the host's status lists 2 members, not 3;
  - `disconnect_ends_group_sessions_too`: `HostHandle` *Disconnect* → the normal and both group connections close with `KICKED`.

  Open group connections in this task with `transport::connect_with` + `auth::client_handshake` directly (the `rdesk-core` support comes in Task 7), as `crates/host/tests/server_access.rs` does for tickets.

- [ ] **Step 2: Run it and see it fail**

Run: `cargo test -p rdesk-client --test group`
Expected: FAIL — the second group connection replaces the normal session (or the first group one), because the host still has one slot.

- [ ] **Step 3: Implement** the rules above in `server.rs`, `Kind` in `session::run` (`Kind::Group` runs today's code path minus video and audio: it accepts no `Acks`/`Audio` streams, and lists only `Feature::Group`, `RelativeMouse`, `LockKeys`, `ClipboardImage` to it), and `HostStatus.group`.

- [ ] **Step 4: Add the agent rules as unit tests in `server.rs`** (pure helpers, like `admits`): `fn group_admits(normal: Option<&TicketUser>, normal_alive: bool) -> bool` (false when a live agent holds the slot), tests `group_waits_for_an_agent` and `group_lives_beside_a_person`; run them RED then GREEN.

Run: `cargo test -p rdesk-host --lib server::tests`
Expected: all pass.

- [ ] **Step 5: Run the integration test**

Run: `cargo test -p rdesk-client --test group`
Expected: 1 passed.

- [ ] **Step 6: Commit**

```bash
git add crates/host/src crates/client/tests/group.rs
git commit -m "A computer takes keyboard-and-mouse group sessions beside its one session: they never push it or each other out, and end with it when someone at the computer disconnects"
```

### Task 6: Screens, edge pushes and entry over a group session

**Files:**
- Modify: `crates/host/src/session.rs` (group sessions: owner on every input event; `ExtHost::Screens` after the hello; forward edge pushes; handle `EnterAt`; owner-scoped `ReleaseAll` at start and end)
- Test: `crates/client/tests/group.rs` (add a phase), `crates/host/src/session.rs` unit test for the screen conversion

**Interfaces:**
- Consumes: `Kind::Group(owner)` (Task 5), `Injector::event_from`, `subscribe_edges`, `enter_at`, `edges_exact` (Tasks 2–3), `ExtHost::Screens/EdgePush`, `ExtClient::EnterAt` (Task 1).
- Produces: `fn screen_rects(monitors: &[MonitorDesc]) -> Vec<ScreenRect>` (the same rectangles `fn screens` gives the injector).

Behaviour: in a group session every `InputEvent` from the client goes through `event_from(owner, ..)`; right after `ExtHost::Hello` the host sends `ExtHost::Screens { rects: screen_rects(&monitors), exact: injector.edges_exact().await }` and again whenever it re-sends `InputCmd::Screens`; an edge push whose `owner` matches becomes `ExtHost::EdgePush { side, x, y }` (at most one per 20 ms per side: drop the rest); `EnterAt { x, y }` → `injector.enter_at(owner, x, y)`. A normal session is unchanged (owner `NORMAL`, no screens, no pushes).

- [ ] **Step 1: Write the failing tests**
  - unit: `screen_rects_match_the_injectors_screens` — two `MonitorDesc`s → the same rectangles `fn screens` produces, as `ScreenRect`s;
  - integration phase `a_group_session_hears_its_edges_and_enters_where_it_says`: with a recording input backend installed by `rdesk_host::input::set_input_backend` (start this test's host with `fake_input: false`, as `mobile/src/api/host.rs` does) and a fake screen of 1920×1080 (`capture::set_screen_source`, as `crates/host/tests/no_monitor.rs`): the group connection's extension stream gets `Screens { rects: [0,0,1920,1080], exact: true }`; `EnterAt { x: 0, y: 300 }` then `MouseMoveBy { dx: -40, dy: 0 }` → it gets `EdgePush { side: Left, x: 0, y: 300 }`; the normal session's extension stream gets neither.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-host --lib session::tests::screen_rects` and `cargo test -p rdesk-client --test group`
Expected: FAIL (no `screen_rects`; no `Screens` message).

- [ ] **Step 3: Implement** the behaviour above.

- [ ] **Step 4: Run them and see them pass**

Run: the two commands of Step 2.
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/host/src/session.rs crates/client/tests/group.rs
git commit -m "A group session learns the computer's screens, hears when its pointer pushes an edge, and puts the pointer where it enters"
```

### Task 7: Group sessions from the client

**Files:**
- Modify: `crates/core/src/conn.rs` (`ConnectOpts`, connecting, `UiEvent`, `extensions()`)
- Modify: `crates/client/src/input_only.rs` (`connect_opts` unchanged; no behaviour change — only compile fixes if `ConnectOpts` construction needs the new field)
- Test: `crates/client/tests/group.rs` (switch the group phases to `conn::spawn`), `crates/core/src/conn.rs` unit test

**Interfaces:**
- Consumes: everything above.
- Produces:
  - `ConnectOpts.group: bool` (default `false`); when `true` the client connects with `transport::connect_with(.., ALPN_GROUP)`, opens no video/audio, and `connect_opts` of `input_only` is the base (the coordinator of plan 2 builds on it)
  - `UiEvent::GroupScreens { rects: Vec<ScreenRect>, exact: bool }` and `UiEvent::EdgePush { side: Side, x: i32, y: i32 }` (added in Task 1 Step 4; wired here)
  - an error starting with `transport::GROUP_UNSUPPORTED` becomes `End::Fatal(tf!("The rdesk on {host} is too old for keyboard-and-mouse groups: update it there.", "O rdesk em {host} é antigo demais para grupos de teclado e mouse: atualize-o lá."))` — no reconnect loop

- [ ] **Step 1: Write the failing tests**
  - unit `group_unsupported_is_final`: the function that turns a connect error into an `End` (extract it if it is inline, e.g. `fn connect_end(err: &anyhow::Error, host: &str) -> End`) gives `End::Fatal` containing "too old" for an error starting with `GROUP_UNSUPPORTED`;
  - integration: rewrite the group phases of `crates/client/tests/group.rs` to open group sessions with `conn::spawn(ConnectOpts { group: true, ..input_only::connect_opts(..) }, notify)` and assert on `UiEvent::GroupScreens` / `UiEvent::EdgePush` instead of reading the extension stream by hand.

- [ ] **Step 2: Run them and see them fail**

Run: `cargo test -p rdesk-core --lib conn::tests::group` and `cargo test -p rdesk-client --test group`
Expected: FAIL (no `group` field; no events).

- [ ] **Step 3: Implement** the items above.

- [ ] **Step 4: Run them, then the whole workspace**

Run: the two commands of Step 2, then `cargo test --workspace` (in the background) and `cargo clippy --workspace --all-targets`
Expected: all pass; no new clippy warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/conn.rs crates/client
git commit -m "The client opens keyboard-and-mouse group sessions and hears the computer's screens and edge pushes; an older computer is reported as too old"
```
