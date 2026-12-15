# Teclado e mouse compartilhados — Plano 2: o coordenador do grupo no app

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The desktop app runs a keyboard-and-mouse group: the owner arranges the computers and starts it, the other computers hear of it through their hosts and join with their own accounts, the pointer crosses edges by the arrangement, whoever is touched leads, drops and Parar are safe — all driven by a capture source that is a fake here (the real ones come in plans 3 and 4).

**Architecture:** Pure parts first: the arrangement geometry (`extend/geometry.rs`) and the coordinator state machine (`extend/coordinator.rs`) take events and return what to do, and are unit-tested to the letter. A driver (`extend/driver.rs`) wires a `Capture` (trait; a fake here), one group session per other computer (`conn::spawn` with `ConnectOpts { group: true, .. }`) and the host's relayed mail to the coordinator. Group messages between apps go app → its group session → the other computer's host → `HostStatus.group_mail` → that computer's app (embedded host directly; Windows service through the pipe's status poll). The app glue (`app/extend.rs`) owns the running group, decides on invitations, saves the arrangement, and adds the panel, the Computers action and the tray entries.

**Tech Stack:** Rust 2024, egui/eframe, tray-icon, tokio, postcard (protocol) and serde_json (pipe status).

**Spec:** `docs/superpowers/specs/2026-12-15-teclado-mouse-compartilhado-design.md`

**This is plan 2 of 4.** Plan 1 (protocol and host: group sessions, per-owner input, edge pushes, `EnterAt`, `ConnectOpts.group`) is merged. Plan 3 brings the real capture on Windows and macOS, plan 4 on Linux (X11, Wayland, and the estimated return on Wayland receivers). Until plan 3, `capture::open()` fails on every system and the app hides the group's entry points unless `RDESK_FAKE_CAPTURE=1` (development only).

## Global Constraints

- User-facing strings through `t!`/`tf!`, English first, then Brazilian Portuguese. The action is named "Extend keyboard and mouse…" / "Estender teclado e mouse…".
- Protocol compatibility: variants only appended; the host lists a feature only to clients whose `ExtClient::Hello { rev }` knows it; the client sends a message only when its feature was listed (`extensions()` gate in `crates/core/src/conn.rs`). `EXT_REV` goes from 11 to 12.
- A group request never grants access: a computer joins by opening its own group sessions with its own account, to the computers its own Computers list shows with `Perm::Input`; any other member is a wall for it.
- A group started by **another person** (the relayed mail's `from_user` differs from the signed-in user, or is unknown) never joins by itself: the app asks ("Join" / "Not now"). Mail from the same person joins at once, with a notice.
- No input is captured while no group is on in this app (capture starts with the group and stops with it).
- Every exit from a computer (crossing away, Ctrl+Alt+Esc, someone else leading, a drop, Parar, the app quitting) sends `InputEvent::ReleaseAll` there when the link is up; nothing pressed at home before a crossing is swallowed when let go.
- Returning **through an edge** lands at the proportional height on the edge it crosses; returning **by Ctrl+Alt+Esc, a drop or someone else leading** lands where the pointer left this computer.
- An edge into a computer that is not reachable now (no session, not connected, its screens not known, refused, too old, an AI agent there) is a wall: no crossing, no skipping to the next one.
- Mail older than 60 s, or already there when the app started, is ignored.
- Commits: no `Co-Authored-By` trailer; signed through 1Password SSH (if signing fails, ask the user to unlock it, never bypass). Edit with the editor tools (Python edits brought CRLF before); `touch crates/proto/src/lib.rs` if proto changes seem ignored. `crates/client` UI and `app` code is behind `--features host` (run its tests with it).

## Review Focus

1. A key held at home when the pointer crosses away (Shift, a mouse button) is let go at home, never sent to the other computer — Task 4 test `a_key_held_before_crossing_is_let_go_at_home`.
2. A drop while the pointer is away brings it home at once to where it left, walls that computer, and when it is back it gets the group again — Task 5 tests `a_drop_brings_the_pointer_home_and_walls_that_computer`, `a_computer_back_gets_the_group_again`.
3. A group from someone else, or mail from before the app started, never makes this computer join by itself; a member this account cannot reach is never dialed — Task 7 tests `someone_elses_group_asks_first`, `mail_from_before_the_app_started_is_ignored`, `members_this_account_cannot_reach_are_not_dialed`.
4. Computers of different sizes, and the gaps or overlaps the panel's placeholder sizes leave once the real sizes are known, still cross at the proportional height — Task 3 tests `crossing_into_a_smaller_screen_keeps_the_proportional_height`, `a_gap_between_computers_still_crosses`.
5. Ctrl+Alt+Esc while away comes home where the pointer left; neither the Esc nor Ctrl/Alt stays down on the other computer — Task 4 test `ctrl_alt_esc_comes_home_where_it_left`.

---

### Task 1: Screens again when this computer's monitors change

**Files:**
- Modify: `crates/host/src/session.rs`
- Test: `crates/client/tests/group_screens.rs` (new binary: its own `RDESK_CONFIG_DIR` and screen source)

**Interfaces:**
- Consumes: plan 1's `screens_tx` (watch of `Vec<ScreenRect>`) and `monitors` in `session::run`.
- Produces: nothing new; `ExtHost::Screens` now really comes again when the monitors change.

A group session watches the monitors: every `SCREENS_EVERY = Duration::from_secs(2)` it asks `capturer.monitors()`; when the list differs (by `input_rect`s) it replaces `monitors`, sends `InputCmd::Screens(screens(&list))` and `screens_tx.send_replace(screen_rects(&list))`. Normal sessions are unchanged.

- [ ] **Step 1: Write the failing test** `a_monitor_plugged_in_reaches_the_group`: a screen source (`rdesk_host::capture::set_screen_source`) whose `list()` returns one 1920×1080 monitor until a static `AtomicBool PLUGGED` is set, then also a 1280×1024 one at x 1920; host started with `fake_capture: false, fake_input: true`; a raw group session (as `crates/client/tests/group.rs` `login` + `extensions`) gets `Screens { rects: [0,0,1920,1080], exact: true }`; set `PLUGGED`; within 6 s it gets `Screens { rects: [0,0,1920,1080], [1920,0,1280,1024], exact: true }`.
- [ ] **Step 2: Run it and see it fail.** Run: `cargo test -p rdesk-client --test group_screens`. Expected: FAIL (no second `Screens`).
- [ ] **Step 3: Implement** the watch above (a task in `run` for `Kind::Group` only, ended with the session).
- [ ] **Step 4: Run it.** Expected: PASS; `cargo test -p rdesk-client --test group` still passes.
- [ ] **Step 5: Commit:** `git commit -m "A group session hears this computer's screens again when a monitor is plugged in or out"`

### Task 2: Group mail through the host

**Files:**
- Modify: `crates/proto/src/msg.rs`, `crates/proto/src/tests.rs`, `crates/host/src/session.rs`, `crates/host/src/control.rs`, `crates/core/src/conn.rs`
- Test: `crates/proto/src/tests.rs`, `crates/client/tests/group.rs` (a phase), `crates/core/src/conn.rs` (unit)

**Interfaces:**
- Produces (proto, all `Debug, Clone, PartialEq, Serialize, Deserialize`):
  - `pub struct GroupPlace { pub host: [u8; 32], pub name: String, pub x: i32, pub y: i32 }` — where that computer's screen coordinates start in the arrangement plane
  - `pub struct GroupPlan { pub id: u64, pub members: Vec<GroupPlace> }`
  - `pub enum GroupMsg { Start(GroupPlan), Lead { id: u64, by: [u8; 32] }, Stop { id: u64 } }`
  - `ExtClient::Group(GroupMsg)` appended after `EnterAt`; `Feature::GroupMail` appended after `Group`; `EXT_REV = 12` with history line "12: group mail between apps, through the hosts"
- Produces (host, `control.rs`): `pub struct GroupMail { pub seq: u64, pub at: SystemTime, pub from: String, pub from_user: Option<i64>, pub msg: GroupMsg }`; `HostStatus.group_mail: Vec<GroupMail>` (`#[serde(default)]`, newest last, at most `MAX_GROUP_MAIL = 16`); `Reporter::group_mail(from: String, from_user: Option<i64>, msg: GroupMsg)` numbers it (`seq` from 1, per host process).
- Produces (core): `close::KICKED` with reason `b"agent"` ends a session with `End::Fatal(tf!("An AI agent started working on {host}: it left the keyboard-and-mouse group.", "Um agente de IA começou a trabalhar em {host}: ele saiu do grupo de teclado e mouse."))`.

The host lists `Feature::GroupMail` to group sessions with `rev >= 12`, and only from those takes `ExtClient::Group(msg)` into `Reporter::group_mail(who, user id, msg)` (ignored from normal sessions). The client sends `ExtClient::Group(_)` only when `Feature::GroupMail` was listed.

- [ ] **Step 1: Write the failing tests**
  - proto: `group_mail_round_trips` (each `GroupMsg` variant through postcard) and the order test extended (`ExtClient::Group` tag right after `EnterAt`'s);
  - core unit: `an_agent_taking_over_says_so` — the close mapping for `KICKED`/`b"agent"` gives `End::Fatal` containing "AI agent" or "agente de IA";
  - integration phase in `group.rs` `group_mail_reaches_the_hosts_status`: the raw group session's extensions stream (rev `EXT_REV`) lists `Feature::GroupMail`, sends `ExtClient::Group(GroupMsg::Stop { id: 7 })`; within 2 s `status().group_mail.last()` is `{ seq: 1, from: <its label>, from_user: None, msg: Stop { id: 7 } }`; the same message from the normal session adds nothing.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-proto`, `cargo test -p rdesk-core --lib conn::tests::an_agent`, `cargo test -p rdesk-client --test group`. Expected: compile errors (no `GroupMsg`, `group_mail`).
- [ ] **Step 3: Implement** the items above; `ExtCtx` gets `from_user: Option<i64>` (the ticket's `user_id`).
- [ ] **Step 4: Run them.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "Group mail: an app tells the other computers' apps about the group through their hosts"`

### Task 3: The arrangement's geometry

**Files:**
- Create: `crates/client/src/extend/mod.rs` (`pub mod geometry; pub mod coordinator; pub mod capture; pub mod driver;` as they come), `crates/client/src/extend/geometry.rs`
- Modify: `crates/client/src/lib.rs` (`pub mod extend;`)

**Interfaces:**
- Produces:
  - `pub type HostId = [u8; 32];`
  - `pub struct Placed { pub host: HostId, pub origin: (i32, i32), pub screens: Vec<ScreenRect> }` (screens in that computer's own coordinates)
  - `pub enum Crossing { To { host: HostId, x: i32, y: i32 }, Wall }` (`Debug, PartialEq`)
  - `pub fn cross(layout: &[Placed], from: HostId, side: Side, at: (i32, i32), reachable: &dyn Fn(&HostId) -> bool) -> Crossing` — `at` in `from`'s coordinates, the result in the target's

The rule (the spec leaves it to the builder): in the plane (screen + origin), `S` = the screen of `from` holding `at` (else the nearest one). Candidates are the screens of the *other* computers beyond `S` on `side` (for `Right`: centre x greater than `S`'s centre x) whose span on the other axis overlaps `S`'s. Pick the one whose near edge is closest to `S`'s far edge (a negative distance — overlap — counts as closest), ties to the one whose span holds `at`. None → `Wall`; its computer not `reachable` → `Wall`. Otherwise the entry is on its near edge (`Right` → its left column, `Left` → its right column `x + w - 1`, likewise for rows) at the same *proportion* of the screen's height (width for `Top`/`Bottom`): `t = (at − S.start) / S.len`, `entry = T.start + floor(t · T.len)`, clamped into `T`.

- [ ] **Step 1: Write the failing tests** (one host = `[n; 32]`):
  - `crossing_right_enters_on_the_left_edge`: A `[0,0,1920,1080]` at (0,0); B `[0,0,1280,720]` at (1920,0); `cross(.., A, Right, (1919, 540), all)` = `To { B, 0, 360 }`;
  - `crossing_into_a_smaller_screen_keeps_the_proportional_height`: back: `cross(.., B, Left, (0, 360), all)` = `To { A, 1919, 540 }`; and `(0, 719)` → `To { A, 1919, 1078 }`;
  - `a_gap_between_computers_still_crosses`: B at (2100, 0) (a 180 gap) → still `To { B, 0, 360 }`; B at (1800, 0) (overlap 120) → same;
  - `the_nearest_neighbour_wins_and_an_unreachable_one_is_a_wall`: C `[0,0,1920,1080]` at (3200,0); from A Right → B; with `reachable = |h| h != B` → `Wall` (not C);
  - `no_neighbour_is_a_wall`: from A `Left` → `Wall`;
  - `crossing_up_and_between_remotes`: D `[0,0,1920,1080]` at (0,-1080): `cross(.., A, Top, (960, 0), all)` = `To { D, 960, 1079 }`; `cross(.., B, Right, (1279, 100), all)` with C at (3200,0) = `To { C, 0, 150 }`;
  - `a_computer_with_two_screens_uses_the_one_held`: A with `[0,0,1920,1080]` and `[1920,0,1920,1080]`, B at (3840,0) → from A `Right` at (3839, 540) = `To { B, 0, 360 }`.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-client --lib extend::geometry`. Expected: compile errors.
- [ ] **Step 3: Implement `cross`.**
- [ ] **Step 4: Run them.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "Where the pointer lands when it leaves a computer by an edge, by the group's arrangement"`

### Task 4: The coordinator: crossing and where the input goes

**Files:**
- Create: `crates/client/src/extend/coordinator.rs`

**Interfaces:**
- Consumes: `cross`, `Placed`, `HostId` (Task 3); `GroupPlan`, `GroupMsg` (Task 2).
- Produces:
  - `pub enum Local { Motion { dx: i32, dy: i32 }, Edge { side: Side, x: i32, y: i32 }, Key { key: Key, down: bool }, Button { button: MouseButton, down: bool }, Scroll { dx: f32, dy: f32 } }` — physical input on this computer only; `Edge` when the pointer, at home, pushes past the outer edge of this computer's screens at (`x`, `y`)
  - `pub enum Verdict { Pass, Swallow }`
  - `pub enum Out { Send(HostId, InputEvent), Enter(HostId, i32, i32), Grab(bool), Warp(i32, i32), Announce(GroupMsg), AnnounceTo(HostId, GroupMsg), Notice(String), Ended }` (`Debug, PartialEq`)
  - `pub enum Where { Home, At(HostId) }`
  - `pub struct Coordinator` with `pub fn new(me: HostId, plan: GroupPlan, my_screens: Vec<ScreenRect>) -> Self`, `pub fn local(&mut self, ev: Local) -> (Verdict, Vec<Out>)`, `pub fn screens(&mut self, host: HostId, rects: Vec<ScreenRect>)`, `pub fn edge_push(&mut self, host: HostId, side: Side, x: i32, y: i32) -> Vec<Out>`, `pub fn replan(&mut self, plan: GroupPlan) -> Vec<Out>`, `pub fn where_(&self) -> Where`, `pub fn plan(&self) -> &GroupPlan`
  - (Task 5 adds the rest to the same struct.)

Rules:
- A computer is reachable when it is in the plan, its link is up (Task 5; up by default here) and its screens are known. `me` is always reachable (its screens: `my_screens`).
- Home: every `Local` passes. `Edge` → `cross`; `To` another computer → `[Grab(true), Enter(h, x, y)]`, verdict `Swallow`, `where = At(h)`, and the point where it left is remembered (`x`, `y` of the edge). `Wall` → nothing.
- At(h): `Motion` → `Send(h, MouseMoveBy)` split into `i16` steps; `Key`/`Button` down → `Send` and remembered as sent; up → `Send` if it was sent, else (pressed before crossing) `Pass` with nothing sent; `Scroll` → `Send(h, Scroll)`. Everything else is `Swallow`.
- Ctrl+Alt+Esc (either Ctrl and either Alt down, then `Escape` down) while `At(h)`: the Esc is swallowed and `[Send(h, ReleaseAll), Warp(left), Grab(false)]`, `where = Home`; the Ctrl/Alt ups that follow pass if pressed at home, are swallowed otherwise. At home it passes untouched.
- `edge_push(h, ..)` while `At(h)`: `cross(from h)`; `To me` → `[Send(h, ReleaseAll), Warp(x, y), Grab(false)]`, `Home`; `To` another `r` → `[Send(h, ReleaseAll), Enter(r, x, y)]`, `At(r)`; `Wall` → nothing. A push from a computer the pointer is not at is ignored.
- `replan` keeps `where` if that computer is still in the plan, else comes home (as Ctrl+Alt+Esc) — and returns `Announce(Start(plan))`.

- [ ] **Step 1: Write the failing tests** (A = me `[0,0,1920,1080]` at (0,0), B `[0,0,1280,720]` at (1920,0), screens of B known):
  - `crossing_away_grabs_and_enters`: `local(Edge { Right, 1919, 540 })` = `(Swallow, [Grab(true), Enter(B, 0, 360)])`; then `Motion { dx: 40000, dy: -3 }` = `(Swallow, [Send(B, MouseMoveBy{32767,-3}), Send(B, MouseMoveBy{7233,0})])`;
  - `a_key_held_before_crossing_is_let_go_at_home`: `Key{ShiftLeft, down}` at home passes; cross; `Key{KeyA, down}`/`up` are sent; `Key{ShiftLeft, up}` = `(Pass, [])`; same for `Button{Left}`;
  - `an_edge_push_brings_it_home_at_the_proportional_height`: after crossing, `edge_push(B, Left, 0, 100)` = `[Send(B, ReleaseAll), Warp(1919, 150), Grab(false)]`;
  - `ctrl_alt_esc_comes_home_where_it_left`: cross at (1919, 540); `ControlLeft`, `AltLeft` down (sent); `Escape` down = `(Swallow, [Send(B, ReleaseAll), Warp(1919, 540), Grab(false)])`; then `ControlLeft` up and `AltLeft` up are `(Swallow, [])`; at home Ctrl+Alt+Esc passes;
  - `a_push_into_a_wall_stays`: B pushes `Right` with nobody there → `[]`, still `At(B)`;
  - `an_edge_into_nobody_passes`: at home, `Edge { Left, 0, 10 }` = `(Pass, [])`.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-client --lib extend::coordinator`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "The group's coordinator: the pointer crosses away and back, and keys go where they were pressed"`

### Task 5: The coordinator: who leads, drops, Parar

**Files:**
- Modify: `crates/client/src/extend/coordinator.rs`

**Interfaces:**
- Produces on `Coordinator`: `pub fn link(&mut self, host: HostId, up: bool) -> Vec<Out>`, `pub fn refused(&mut self, host: HostId, why: String) -> Vec<Out>`, `pub fn mail(&mut self, msg: GroupMsg) -> Vec<Out>`, `pub fn stop(&mut self) -> Vec<Out>`, `pub fn quit(&mut self) -> Vec<Out>`, `pub fn leading(&self) -> bool`

Rules:
- Leading starts `false`. The first `Local` while not leading makes it leading and adds `Announce(Lead { id, by: me })` (whatever else that event does).
- `mail(Lead { by })` for this group with `by != me`: not leading; `At(h)` → `[Send(h, ReleaseAll), Warp(left), Grab(false)]`, `Home`.
- `link(h, false)`: `h` is a wall; `At(h)` → `[Warp(left), Grab(false), Notice(tf!("Lost the connection to {name}: the pointer is back here.", "A conexão com {name} caiu: o ponteiro voltou para cá."))]`, `Home` (no `ReleaseAll`: the host releases a session's keys when it ends). `link(h, true)` after a `false`: reachable again (once its screens come), `[AnnounceTo(h, Start(plan)), Notice(tf!("{name} is back in the keyboard-and-mouse group.", "{name} voltou ao grupo de teclado e mouse."))]`.
- `refused(h, why)`: a wall for good (until a new plan), `[Notice(tf!("{name} left the keyboard-and-mouse group: {why}", "{name} saiu do grupo de teclado e mouse: {why}"))]`, and home as for a drop if the pointer was there.
- `stop()` (Parar here) → home as for Ctrl+Alt+Esc if away, then `[Announce(Stop { id }), Ended]`; `mail(Stop { id })` for this group → the same without the `Announce`; `quit()` (app closing) → home, `[Ended]` without announcing (the others carry on).
- Mail for another group id is ignored.

- [ ] **Step 1: Write the failing tests:** `touching_here_makes_this_computer_lead` (first `Motion` adds `Announce(Lead{..})` once; a second does not), `someone_else_leading_brings_the_pointer_home`, `a_drop_brings_the_pointer_home_and_walls_that_computer` (after `link(B, false)`, `Edge{Right}` at home = `(Pass, [])`), `a_computer_back_gets_the_group_again`, `a_refusal_is_a_wall_with_a_notice`, `stop_here_tells_everyone_and_ends`, `stop_from_elsewhere_ends_without_telling`, `quitting_here_ends_only_here`, `mail_for_another_group_is_ignored`.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-client --lib extend::coordinator`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "The group's coordinator: whoever is touched leads, a dropped computer is a wall until it is back, and Parar ends the group everywhere"`

### Task 6: Capture and the driver, against a real host

**Files:**
- Create: `crates/client/src/extend/capture.rs`, `crates/client/src/extend/driver.rs`
- Test: `crates/client/tests/extend.rs` (new binary)

**Interfaces:**
- Consumes: `Coordinator` and its types (Tasks 4–5), `ConnectOpts.group` (plan 1), `GroupMsg` (Task 2).
- Produces:
  - `pub trait Capture: Send + Sync { fn screens(&self) -> Vec<ScreenRect>; fn start(&self, sink: Box<dyn FnMut(Local) -> Verdict + Send>) -> Result<()>; fn grab(&self, on: bool); fn warp(&self, x: i32, y: i32); fn locks(&self) -> (bool, bool); fn stop(&self); }` — `sink` is called on the capture's own thread and must answer at once
  - `pub fn open() -> Result<Box<dyn Capture>>` — `Err(t!("Keyboard and mouse capture is not available on this system yet.", "A captura de teclado e mouse ainda não está disponível neste sistema."))` everywhere; with `RDESK_FAKE_CAPTURE=1`, a `Fake` showing one 1920×1080 screen
  - `pub fn available() -> bool` (= `open()` would succeed)
  - `pub struct Fake` (public, for tests and development): `Fake::new(screens: Vec<ScreenRect>)`, `fn push(&self, ev: Local) -> Verdict` (calls the sink), `fn calls(&self) -> Vec<FakeCall>` with `pub enum FakeCall { Grab(bool), Warp(i32, i32) }`
  - `pub struct Setup { pub me: HostId, pub plan: GroupPlan, pub capture: Option<Arc<dyn Capture>>, pub dial: Box<dyn Fn(&GroupPlace) -> Option<ConnectOpts> + Send>, pub password: Option<Zeroizing<String>>, pub notify: Box<dyn Fn(String) + Send + Sync> }` (`password`: tests only; the app's sessions use tickets and answer `None`; `capture: None`: this computer only receives — it still opens its sessions, to carry Lead/Stop mail and Parar, but never leads; the driver says so once through `notify`: "This computer only receives in the group: {why}" / "Este computador só recebe no grupo: {why}")
  - Every session the driver opens is `input_only::connect_opts(dial(..))` with `group: true` and `clipboard: true` (the clipboard stays in step across the group, as in keyboard-and-mouse sessions)
  - `pub fn start(setup: Setup, rt: &tokio::runtime::Handle) -> Result<Running>`; `Running::{mail(&self, GroupMsg), replan(&self, GroupPlan), stop(&self), quit(&self), state(&self) -> State}` where `pub struct State { pub id: u64, pub at: Where, pub leading: bool, pub members: Vec<(HostId, String, Member)> }` and `pub enum Member { Me, Connecting, Up, Down, Out(String) }`

The driver keeps the `Coordinator` in an `Arc<Mutex<_>>`: the capture's sink locks it and calls `local`, everything else is one tokio task reading a channel of member events (`UiEvent::Status(Connected)` → `link(h, true)`, `Status(Retrying|Reconnecting)` after a connect → `link(h, false)`, `GroupScreens` → `screens`, `EdgePush` → `edge_push`, `Fatal(why)` → `refused`). Outs run on that task: `Send` → `Cmd::Input`; `Enter` → `Cmd::Ext(EnterAt)` then `Cmd::Ext(Locks { caps, num })` from `capture.locks()`; `Grab`/`Warp` → the capture; `Announce` → `Cmd::Ext(Group(msg))` to every connected member; `AnnounceTo` to one; `Notice` → `notify`; `Ended` → `Cmd::Quit` to every session, `capture.stop()`. On start: capture started, one `conn::spawn` per member but `me` for which `dial` gives options (with `group: true`; none → `refused(h, t!("not reachable with your account", "fora do alcance da sua conta"))`), and `Announce(Start(plan))` to each as it connects.

- [ ] **Step 1: Write the failing test** `a_group_crosses_to_a_real_host_and_back` (host B in process as in `group.rs`, fake capture input, fake screen source 1280×720 + 800×600; A = `[7; 32]` with `Fake::new([0,0,1920,1080])`; plan `{ id: 1, A at (0,0), B at (1920,0) }`; `dial` gives B's password `ConnectOpts`):
  - within 30 s `state()` shows B `Up`, and B's `status().group_mail` holds `Start(plan)`;
  - `fake.push(Edge { Right, 1919, 540 })` = `Swallow`; `calls()` ends with `Grab(true)`;
  - `fake.push(Motion { dx: -40, dy: 0 })`; within 5 s `calls()` ends with `Warp(1919, 540)`, `Grab(false)` (B pushed its left edge at (0, 360));
  - `running.stop()`: within 5 s B's `group_mail` last is `Stop { id: 1 }` and `status().group` is empty.
  - (same binary, after the above) `a_computer_without_capture_only_receives`: a second `start` with `capture: None` connects to B and announces `Start`, and `state().leading` stays `false`.
- [ ] **Step 2: Run it and see it fail.** Run: `cargo test -p rdesk-client --test extend`. Expected: compile errors.
- [ ] **Step 3: Implement** `capture.rs` and `driver.rs`.
- [ ] **Step 4: Run it.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "The group runs: one session to each computer, the capture's input routed by the coordinator"`

### Task 7: The app's side: mail, invitations, the saved arrangement

**Files:**
- Create: `crates/client/src/app/extend.rs`
- Modify: `crates/client/src/app/mod.rs` (`AppCmd::GroupMail`, owning `extend::Extend`), `crates/host/src/ipc.rs` (`RemoteHost::set_fast(bool)`: status every 200 ms instead of 1 s)

**Interfaces:**
- Consumes: `driver::{start, Setup, Running}`, `GroupMail` (Task 2), the app's `Session`, its Computers list (`Vec<Machine>`), the host's fingerprint and `Reporter`.
- Produces:
  - `pub(super) struct Saved { pub places: Vec<SavedPlace> }` with `SavedPlace { host: String /* format_host_id */, x: i32, y: i32 }`, kept in `extend.toml` (`config::load_toml`/`save_toml`); `Saved::plan(&self, id: u64, me: (HostId, String), machines: &[Machine]) -> GroupPlan` (members in `places` that are online)
  - `pub(super) fn new_mail(mail: &[GroupMail], last: &mut Option<u64>, now: SystemTime) -> Vec<GroupMail>` — first call only sets `last` (returns nothing); later, mail with `seq` above `last` and at most 60 s old; `seq` below `last` (the host restarted) starts over from 0
  - `pub(super) enum Invite { Join, Ask { who: String } }` and `pub(super) fn invite(mail: &GroupMail, me: i64) -> Invite` (`from_user == Some(me)` → `Join`)
  - `pub(super) fn dial_for(machines: &[Machine], session: &Session, place: &GroupPlace) -> Option<ConnectOpts>` — `None` unless a listed machine has that `endpoint_id`, `can_access` and `Perm::Input`; built as `agents.rs` builds its options (move that builder into a shared `pub(crate) fn machine_opts(session, m) -> Result<ConnectOpts>` in `agents.rs` and use it from both)
  - `pub(super) struct Extend` with `fn start(&mut self, plan)`, `fn on_mail(&mut self, mail: GroupMail) -> Option<Invite>`, `fn accept(&mut self)`, `fn stop(&mut self)`, `fn quit(&mut self)`, `fn state(&self) -> Option<State>`

The app polls its `Reporter` (embedded host or service) every 100 ms on its runtime for new mail and sends `AppCmd::GroupMail(mail)`, requesting a repaint. `Start` for no running group → `invite`: `Join` starts the driver (with `capture::open().ok()`: without a capture it joins to receive only) (toast "This computer joined the keyboard-and-mouse group with {names}." / "Este computador entrou no grupo de teclado e mouse com {names}."); `Ask` keeps it pending for Task 8's prompt. Mail for the running group goes to `Running::mail`. While a group runs, `RemoteHost::set_fast(true)`.

- [ ] **Step 1: Write the failing tests** (in `app/extend.rs`, `--features host`): `mail_from_before_the_app_started_is_ignored`, `new_mail_is_taken_once_and_old_mail_is_dropped` (70 s old → dropped), `a_host_restart_starts_the_count_over`, `someone_elses_group_asks_first` (`from_user: Some(9)`, me 3 → `Ask`; `None` → `Ask`; `Some(3)` → `Join`), `members_this_account_cannot_reach_are_not_dialed` (not listed, no `Perm::Input`, `can_access: false` → `None`), `the_arrangement_is_saved_and_read_back`.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-client --features host --lib app::extend`. Expected: compile errors.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run them, and `cargo test -p rdesk-client --features host`.** Expected: PASS.
- [ ] **Step 5: Commit:** `git commit -m "The app hears of a group through its host: its owner's own computers join by themselves, anyone else's asks first"`

### Task 8: The panel, the Computers action and the tray

**Files:**
- Create: `crates/client/src/app/extend_panel.rs`
- Modify: `crates/client/src/app/computers.rs` (the action), `crates/client/src/app/tray.rs`, `crates/client/src/app/mod.rs`, `crates/client/src/app/gallery.rs` (two samples)

**Interfaces:**
- Consumes: `Extend`, `Saved`, `State` (Tasks 6–7), `capture::available()`.
- Produces: `pub(super) fn snap(others: &[(i32, i32, i32, i32)], moving: (i32, i32, i32, i32)) -> (i32, i32)` — the moving box's new top-left: each of its edges within `SNAP = 40` plane units of another box's opposite or same edge snaps onto it (x and y independently, the nearest one); otherwise unchanged.

- **Computers:** "Extend keyboard and mouse…" / "Estender teclado e mouse…" in the toolbar (icon `icons::KEYBOARD`), shown only when the host feature is on, `capture::available()`, and this computer's host is running; it opens the panel.
- **Panel** (a window over the page): this computer's screens (`capture.screens()`) as one box in the middle, at (0,0); the online computers with `Perm::Input` as a list to drag in; boxes in the plane at 1/10 scale, a remote's size its known screens or 1920×1080 until known; dragging snaps (`snap`); "Start" / "Começar" saves `extend.toml` and starts; while running, moves are sent with `replan`, and the button is "Stop" / "Parar".
- **Tray:** while a group runs, a disabled line "Keyboard and mouse: {names}" / "Teclado e mouse: {names}" and "Stop the group" / "Parar o grupo" (`AppCmd::StopGroup`); while none runs and the action is available, "Extend keyboard and mouse…" (`AppCmd::OpenExtend`).
- **Invitation:** a dialog "{who} wants to add this computer to a keyboard-and-mouse group with {names}." / "{who} quer incluir este computador num grupo de teclado e mouse com {names}.", buttons "Join" / "Entrar" and "Not now" / "Agora não"; notices from the driver as toasts.
- Quitting the app calls `Extend::quit()` before the host stops.

- [ ] **Step 1: Write the failing tests:** `snap_pulls_a_box_onto_its_neighbour` (others `[(0,0,1920,1080)]`, moving `(1950, 30, 1280, 720)` → `(1920, 0)`), `snap_leaves_a_far_box_alone` (`(2100, 300, ..)` → unchanged), `snap_aligns_tops_and_sides_independently`.
- [ ] **Step 2: Run them and see them fail.** Run: `cargo test -p rdesk-client --features host --lib app::extend_panel`. Expected: compile errors.
- [ ] **Step 3: Implement** the snap, then the UI above; add gallery samples `extend-panel` (three computers, one dragged) and `extend-invite`.
- [ ] **Step 4: Run** the snap tests, the gallery test (`cargo test -p rdesk-client --features host --test ui_gallery`, accepting the two new snapshots the way the gallery test documents), `cargo test --workspace` (in the background) and `cargo clippy --workspace --all-targets`. Expected: all pass, no new warnings.
- [ ] **Step 5: Check by hand** with `RDESK_FAKE_CAPTURE=1` on Windows: the action, the panel, Start, the tray line and Stop, and an invitation from another account.
- [ ] **Step 6: Commit:** `git commit -m "Extend keyboard and mouse: arrange the computers, start and stop the group from the app or the tray, and answer an invitation"`
