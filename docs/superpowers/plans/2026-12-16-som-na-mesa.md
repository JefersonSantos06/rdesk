# Som na Mesa — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** While the Mesa (keyboard-and-mouse group) runs, the one computer marked "Ouvir aqui" plays the sound of every other computer of the group, and Macs (macOS 13+) and Linux computers can send their sound, as Windows already does.

**Architecture:** No new connections. The listener turns sound on in the group sessions it already holds with each member, through the `rdesk-core` audio stream that viewer windows already use. Each member gets its own `audio::Player`, and the system mixes them.

Changes by part:
- **Host:** lets a group session hear the computer. `Perm::Audio` joins `GROUP_PERMS`, and a group session gets `Feature::Audio` without `Perm::Screen`.
- **Protocol:** who listens travels in a new group message, `GroupMsg::Listen`. It goes only to members whose host lists the new `Feature::GroupSound`.
- **Capture:** two new sources behind `host::audio::start()`:
  - macOS: ScreenCaptureKit, through `objc2-screen-capture-kit`, weak-linked;
  - Linux: the PulseAudio simple API recording `@DEFAULT_MONITOR@`.

**Tech Stack:**
- Rust 2024.
- Existing crates: `opus` 0.4, `cpal` 0.18, iroh/postcard, egui.
- New: `objc2-screen-capture-kit` 0.3 (with `objc2-core-media` 0.3, the `objc2` 0.6 family `xcap` already pulls in), and `libpulse-binding` + `libpulse-simple-binding` (Linux, feature `screen`).

**Spec:** `docs/superpowers/specs/2026-12-16-som-na-mesa-design.md`. The group itself is in `docs/superpowers/specs/2026-12-15-teclado-mouse-compartilhado-design.md`.

## Global Constraints

- Work on branch `som-na-mesa`, never on main.
- Commits:
  - English, in the repo's sentence style;
  - **no** `Co-Authored-By` trailer;
  - signed through 1Password: if signing fails, ask the person to unlock it, never bypass.
- Sound format is the existing one: Opus, 48 kHz, stereo, 20 ms packets. Every new capture ends in `audio::Encoder` and the `mpsc::Receiver<Vec<u8>>` that `start()` returns (queue `QUEUE` = 10; a full queue drops the packet).
- A group session never gets video.
- The rdesk never mutes or changes the volume of any computer.
- No new macOS permission: Screen Recording only. The app must still open on macOS 11 and 12.
- Mixed versions must not break the group:
  - Existing `GroupMsg`, `GroupPlan`, `Feature` and `ExtClient` variants and fields keep their order and shape. New variants go last.
  - `GroupMsg::Listen` is sent only to members whose features contain `Feature::GroupSound`.
- Every UI string goes through `t!`/`tf!` with English first and Portuguese second, exactly as written in this plan.
- Tests and verification:
  - Client UI and app tests need `--features host`.
  - Linux builds and tests run in Docker `ubuntu:22.04`, as the earlier plans did with `linux-test.sh`. Add `libpulse-dev` to its apt list, and run long jobs in the background.
- Python file edits write with `newline='\n'`.

## Review Focus

1. **The marked computer is removed from the arrangement (Tirar) while the group runs.** Nobody keeps listening to a computer that left, on any member. Pinned in Task 2: `a_listener_that_leaves_the_plan_is_forgotten`.
2. **A member's link drops and comes back while the listener hears it.** Its sound comes back with no click. Pinned in Task 2 (`a_link_coming_back_hears_who_listens`), plus the core keeping `Cmd::Audio` across reconnects.
3. **The listener choice arrives while this computer's invite dialog is still open.** After accepting, it is applied. Pinned in Task 4: `a_listen_heard_before_joining_is_kept`.
4. **The Mac app on macOS 11/12.** It still opens, and the Mesa there says "precisa do macOS 13". Pinned in Task 5 by the CI weak-link check, and in unit tests of the version check.
5. **A member that cannot send.** Old rdesk, the computer not allowing sound, or no sound server: the listener's Mesa page shows why next to its name, instead of silence. Pinned in Task 3: `no_sound_says_why`, and in Task 1's error-path test.

---

### Task 1: The host lets a group session hear the computer

**Files:**
- Modify: `crates/proto/src/msg.rs`. Add `GroupMsg::Listen` and `Feature::GroupSound`, and set `EXT_REV = 13`. Rev doc: "13: who listens in a group, and group sessions hearing the computer".
- Modify: `crates/host/src/session.rs`:
  - `GROUP_PERMS`;
  - the features list for group sessions;
  - `serve_audio` uses `audio::why_not()`;
  - `serve_audio` marks the member's status and logs events.
- Modify: `crates/host/src/audio.rs`. Add `why_not()`; `supported()` becomes `why_not().is_none()`.
- Modify: `crates/host/src/server.rs`. Add `Shared::group_sound`.
- Modify: `crates/host/src/control.rs`. `SessionInfo.sound` and `SessionInfo::group_label`.
- Modify: the Windows notice text in `server.rs` (`start_notice`), and `crates/client/src/app/host_page.rs` (`group_card`). Both use `group_label`.
- Modify: `crates/core/src/conn.rs`. `spawn` stops clearing `opts.audio` for group sessions (video is still cleared). Add `AudioEvent::Error(String)`, emitted before bailing on `AudioHost::Error`.
- Modify: `crates/client/src/audio.rs`. `Player` ignores `AudioEvent::Error`.
- Test: `crates/client/tests/group_sound.rs` (new), `crates/client/tests/group_sound_denied.rs` (new), and unit tests in `control.rs` and `audio.rs`.

**Interfaces:**
- Produces:
  - `rdesk_proto::GroupMsg::Listen { id: u64, at: Option<[u8; 32]> }`, the last variant;
  - `rdesk_proto::Feature::GroupSound`, the last variant, listed to group sessions when `rev >= 13`;
  - `rdesk_host::audio::why_not() -> Option<String>`;
  - `rdesk_core::conn::AudioEvent::Error(String)`;
  - `rdesk_host::control::SessionInfo { …, #[serde(default)] pub sound: bool }` and `SessionInfo::group_label(&self) -> String`.

- [ ] **Step 1: Write the failing tests**

`group_sound.rs`: one `#[tokio::test(flavor = "multi_thread")]` named `a_group_session_hears_the_computer`. Set up the host as in `tests/group.rs` (same `start_host`, `group_session` and `Remembers`), and before starting the host call `rdesk_host::audio::set_source`.
- The source's `available` reads a `static AVAILABLE: AtomicBool` (starts `true`).
- `start` returns a receiver fed by a thread sending one 20 ms Opus packet every 20 ms (encode silence with `opus::Encoder`; add `opus` to the client's dev-dependencies if it is not reachable).

The session is built by `group_session` with `opts.audio = Some(sink)` (the sink pushes every `AudioEvent` into a channel) and `extensions.audio = true`. Asserts, in order:
```rust
// the_group_session_is_offered_the_sound
let f = wait_for(&rx, secs(30), |e| match e { UiEvent::Extensions(f) => Some(f), _ => None }).unwrap();
assert!(f.contains(&Feature::GroupSound) && f.contains(&Feature::Audio));
// it_hears_the_computer
assert!(matches!(audio.recv_timeout(secs(5)), Ok(AudioEvent::Start { sample_rate: 48_000, channels: 2 })));
assert!(matches!(audio.recv_timeout(secs(2)), Ok(AudioEvent::Packet(_))));
// the_computer_says_who_hears_it
assert!(until(secs(5), || host.handle.status().group.iter().any(|s| s.sound)).await);
// turned off: no longer hearing
handle.cmd.send(Cmd::Audio(false)).unwrap();
assert!(until(secs(5), || host.handle.status().group.iter().all(|s| !s.sound)).await);
// a_computer_with_no_sound_says_why
AVAILABLE.store(false, SeqCst);
handle.cmd.send(Cmd::Audio(true)).unwrap();
let why = recv_until(&audio, secs(5), |e| match e { AudioEvent::Error(w) => Some(w), _ => None }).unwrap();
assert!(!why.is_empty());
```
`group_sound_denied.rs`: the host is saved with `HostConfig { port, allow: AllowConfig { audio: false, ..Default::default() }, ..Default::default() }`. Test `a_computer_that_does_not_allow_sound_keeps_it_from_the_group`: the features contain `GroupSound` and not `Audio`; no `AudioEvent::Start` arrives within 2 s.

Unit test `control.rs`, `group_label_says_when_it_hears`: `SessionInfo { client: "Casa".into(), sound: true, .. }.group_label()` is `"Casa (hearing the sound)"` in English, and `"Casa"` with `sound: false` (use the crate's existing language override in tests, as other `t!` tests do). `why_not` with an unavailable source is covered by the integration test's last phase.

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rdesk-client --features host --test group_sound --test group_sound_denied`
Expected: compile errors (`Feature::GroupSound`, `AudioEvent::Error` and `SessionInfo::sound` do not exist).

- [ ] **Step 3: Protocol.** Add `GroupMsg::Listen` and `Feature::GroupSound` as last variants, with doc comments ("Who plays the group's sound now (`None`: nobody); sent only to sessions that list [`Feature::GroupSound`]"), and set `EXT_REV = 13` with the rev doc line.

- [ ] **Step 4: Host.**
- `GROUP_PERMS = Perms::of(&[Perm::Input, Perm::Clipboard, Perm::Audio])`; the comment becomes "A group session types, points, shares the clipboard and may hear the computer."
- In the extensions features: `if rev >= 13 && group { features.push(Feature::GroupSound); if perms.has(Perm::Audio) { features.push(Feature::Audio) } }`. This lists Audio even when `why_not()` is `Some`, so the reason reaches the listener. Normal sessions keep the existing rule.
- `serve_audio` answers `AudioHost::Error(why)` when `audio::why_not()` is `Some(why)`, before calling `start()`.
- For a group session, while the stream sends packets, call `Shared::group_sound(owner, true)` and log `reporter.event(tf!("{who} is hearing this computer's sound", "{who} está ouvindo o som deste computador"), false)`. When the stream ends, call `group_sound(owner, false)` and log `tf!("{who} stopped hearing this computer's sound", "{who} parou de ouvir o som deste computador")`. Get `shared` and `owner` into the stream task the way the task already gets `reporter`.
- `Shared::group_sound(&self, owner: crate::input::Owner, on: bool)` sets `info.sound` on that member and calls `show_group`.
- `why_not()`:
  - with a source: `t!("no sound to send now", "sem som para mandar agora")` when `available()` is false;
  - Windows: `None`;
  - every other system, for now: `Some(t!("this system does not send sound yet", "este sistema ainda não manda som"))`. Tasks 5 and 6 give macOS and Linux their own answer.
- `group_label()` is `client` plus `t!(" (hearing the sound)", " (ouvindo o som)")` when `sound`. The notice uses it in place of `s.client`. `group_card` uses it for the row's title.

- [ ] **Step 5: Core and client.** `spawn` keeps `opts.audio` when `opts.group` (comment: "A group session has no picture to ask for"). `audio_stream` calls `sink(AudioEvent::Error(e.clone()))` on `AudioHost::Error(e)` before bailing. `Player::event` gains `AudioEvent::Error(_) => {}`.

- [ ] **Step 6: Run the tests and watch them pass**

Run: `cargo test -p rdesk-client --features host --test group_sound --test group_sound_denied --test group --test input_only`, then `cargo test -p rdesk-host`
Expected: all pass. `group.rs` still proves a group session has no picture.

- [ ] **Step 7: Commit.** Message: "A keyboard-and-mouse group session may hear the computer when the account and the computer allow sound; the host says who hears it, and who listens travels in its own group message to those that know it".

---

### Task 2: The coordinator knows who listens

**Files:**
- Modify: `crates/client/src/extend/coordinator.rs`, the tests module included.

**Interfaces:**
- Consumes: `GroupMsg::Listen` (Task 1).
- Produces:
  - `Coordinator::listener(&self) -> Option<HostId>`;
  - `Coordinator::listen(&mut self, at: Option<HostId>) -> Vec<Out>`.

- [ ] **Step 1: Write the failing tests** (in the existing tests module, with its `A`/`B` and plan helpers):
```rust
#[test] fn choosing_who_listens_tells_everyone() {
    // c is A's coordinator in a plan {A, B}
    assert_eq!(c.listen(Some(B)), vec![Announce(GroupMsg::Listen { id: 5, at: Some(B) })]);
    assert_eq!(c.listener(), Some(B));
    assert_eq!(c.listen(Some([9; 32])), vec![]); // not a member: ignored
    assert_eq!(c.listener(), Some(B));
}
#[test] fn mail_says_who_listens() {
    assert_eq!(c.mail(GroupMsg::Listen { id: 5, at: Some(A) }), vec![]);
    assert_eq!(c.listener(), Some(A));
    c.mail(GroupMsg::Listen { id: 6, at: None }); // another group's
    assert_eq!(c.listener(), Some(A));
}
#[test] fn a_link_coming_back_hears_who_listens() {
    c.listen(Some(A));
    c.link(B, false);
    assert!(c.link(B, true).contains(&AnnounceTo(B, GroupMsg::Listen { id: 5, at: Some(A) })));
}
#[test] fn a_listener_that_leaves_the_plan_is_forgotten() {
    c.listen(Some(B));
    c.replan(plan_without_b);
    assert_eq!(c.listener(), None);
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test -p rdesk-client --features host --lib coordinator`
Expected: compile errors (no `listen`/`listener`).

- [ ] **Step 3: Implement.**
- Add a field `listener: Option<HostId>` (starts `None`).
- `listen`:
  - returns `[]` when ended, or when `at` is `Some` of a non-member;
  - otherwise sets the listener and returns `[Out::Announce(GroupMsg::Listen { id, at })]`.
- `mail` takes `Listen` for this plan's id the same way, without announcing.
- `link(h, true)` appends `AnnounceTo(h, Listen { id, at: listener })` after the `Start`, only when `listener.is_some()`.
- `take_plan` clears the listener when it is no longer a member.

- [ ] **Step 4: Run and watch them pass.** Same command. Expected: PASS, along with every existing coordinator test.

- [ ] **Step 5: Commit.** Message: "The group's coordinator knows which computer listens, tells a computer that comes back, and forgets one that left".

---

### Task 3: The driver plays the others' sound on the listener

**Files:**
- Modify: `crates/client/src/extend/driver.rs`.
- Test: `crates/client/tests/desk_sound.rs` (new, modeled on `tests/extend.rs`), plus a unit test in `driver.rs`.

**Interfaces:**
- Consumes:
  - `Coordinator::listen`/`listener` (Task 2);
  - `Feature::GroupSound` and `AudioEvent::Error` (Task 1);
  - `crate::audio::Player` (`Player::default()`, `Player::sink(self: &Arc<Self>) -> AudioSink`).
- Produces:
  - `Running::listen(&self, at: Option<HostId>)`;
  - `State { …, pub listener: Option<HostId>, pub hearing: Vec<HostId>, pub no_sound: Vec<(HostId, String)> }`;
  - `pub(crate) fn no_sound(features: Option<&[Feature]>, listening: bool, error: Option<&str>) -> Option<String>`.

- [ ] **Step 1: Write the failing tests.**

Unit test `no_sound_says_why` in `driver.rs`:
```rust
use Feature::*;
assert_eq!(no_sound(None, true, None), None); // not known yet
assert_eq!(no_sound(Some(&[Group, GroupMail]), false, None).as_deref(), Some("older rdesk version"));
assert_eq!(no_sound(Some(&[GroupSound]), true, None).as_deref(), Some("does not let you hear its sound"));
assert_eq!(no_sound(Some(&[GroupSound]), false, None), None); // only matters to the listener
assert_eq!(no_sound(Some(&[GroupSound, Audio]), true, Some("needs macOS 13")).as_deref(), Some("needs macOS 13"));
assert_eq!(no_sound(Some(&[GroupSound, Audio]), true, None), None);
```
(The strings are the English side of `t!`: "older rdesk version" / "versão do rdesk antiga", "does not let you hear its sound" / "não deixa ouvir o som".)

`desk_sound.rs`: test `the_listener_hears_the_other_computer`. Host B is set up as in `tests/extend.rs`, with a fake `audio::set_source` as in Task 1. The driver A has plan `{A: "Mac", B: "Casa"}`, `capture: Err("test".into())`, and password dial.
- Wait for B `Up`.
- `running.listen(Some(A))`. Within 10 s, `running.state().hearing == vec![b]`, and B's `host.status().group_mail` contains `GroupMsg::Listen { id: 1, at: Some(A) }`. Also `host.status().group[0].sound`.
- `running.listen(Some(b))`. Within 5 s, `hearing` is empty and B's `group[0].sound` is false.
- `running.stop()`.

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test -p rdesk-client --features host --lib driver` and `cargo test -p rdesk-client --features host --test desk_sound`
Expected: compile errors.

- [ ] **Step 3: Implement.**
- `Ev::Listen(Option<HostId>)` → `coord.listen(at)`. `Running::listen` sends it.
- The driver keeps:
  - each member's features, from `UiEvent::Extensions`;
  - a `Player` per member;
  - `listening: bool`;
  - a shared `Arc<Mutex<…>>` with `hearing: HashSet<HostId>` and `errors: HashMap<HostId, String>`, which `Running::state` reads.
- `dial_one` builds `opts.audio = Some(…)`, a sink that forwards to that member's `Player`:
  - `Start` adds the member to `hearing`;
  - `Stop` removes it;
  - `Error(why)` records `errors[h]`.
- `dial_one` also sets `opts.extensions.audio = self.listening`.
- After every event in `run`, the driver compares `coord.listener() == Some(me)` with `listening`. When they differ, it sends `Cmd::Audio(wanted)` to every session, flips `listening`, and on turning off clears `errors`.
- In `run_outs`, `Announce`/`AnnounceTo` of a `GroupMsg::Listen` skips members whose features lack `GroupSound`.
- The `Fatal` and `sync` removals drop that member's player. `end()` drops all players.
- `State.no_sound` is the members (not me) for which `no_sound(features, listening, error)` is `Some`.

- [ ] **Step 4: Run and watch them pass.** Same commands, plus `--test extend`. Expected: PASS.

- [ ] **Step 5: Commit.** Message: "The computer that listens turns sound on in its group sessions and plays each other computer's sound; the others only answer, and an old one is not told".

---

### Task 4: The Mesa page marks who listens

**Files:**
- Modify: `crates/client/src/app/extend.rs`:
  - `Saved.listener`, `Saved::listener`, `Saved::set_listener`;
  - `Decision::Heard`;
  - `Extend::listen` and the `heard` field;
  - applying `heard` in `start`.
- Modify: `crates/client/src/app/extend_panel.rs`:
  - the "Ouvir aqui" rows (this computer's included) and the reasons;
  - `Action::Listen`;
  - gallery screens.
- Modify: `crates/client/src/app/mod.rs` (`desk_page`).

**Interfaces:**
- Consumes:
  - `Running::listen`;
  - `State.listener` and `State.no_sound` (Task 3);
  - `GroupMsg::Listen` (Task 1).
- Produces:
  - `Saved { places, #[serde(default)] pub listener: Option<String> }`, holding the host ID as `format_host_id` writes it;
  - `Saved::listener(&self) -> Option<HostId>`;
  - `Saved::set_listener(at: Option<HostId>) -> Result<()>`, which loads, sets and saves;
  - `Decision::Heard(u64, Option<HostId>)`;
  - `Extend::listen(&self, at: Option<HostId>)`;
  - `Action::Listen(Option<HostId>)`;
  - `Panel { …, pub(super) listener: Option<HostId> }`;
  - `Panel::show(&mut self, ui, running: Option<&str>, may_join: &[(HostId, String)], no_sound: &[(HostId, String)]) -> Option<Action>`.

- [ ] **Step 1: Write the failing tests** (in `extend.rs`'s tests module, with its helpers):
```rust
#[test] fn the_listener_is_saved_and_read_back() { /* Saved with listener Some(B) → save → load → listener() == Some(B); a file without `listener` loads as None */ }
#[test] fn a_listen_for_the_running_group_goes_to_it() {
    assert_eq!(decide(&mail(1, 0, Some(7), GroupMsg::Listen { id: 3, at: Some(B) }), Some(3), &[], ME, Some(7)),
               Decision::ToGroup(GroupMsg::Listen { id: 3, at: Some(B) }));
}
#[test] fn a_listen_heard_before_joining_is_kept() {
    assert_eq!(decide(&mail(1, 0, Some(7), GroupMsg::Listen { id: 3, at: Some(B) }), None, &[], ME, Some(7)),
               Decision::Heard(3, Some(B)));
}
```

- [ ] **Step 2: Run and watch them fail**

Run: `cargo test -p rdesk-client --features host --lib app::extend`
Expected: compile errors.

- [ ] **Step 3: Implement.**
- `poll`:
  - on `Heard`, store `heard = Some((id, at))` and call `Saved::set_listener(at)`;
  - on `ToGroup(Listen{..})`, also call `Saved::set_listener(at)`.
- `start` ends by mailing the running group `GroupMsg::Listen { id, at }` when `heard` is for `plan.id`. This uses `Running::mail`, so it applies here without announcing.
- `Extend::listen` calls `running.listen(at)` (when running) and `Saved::set_listener(at)`.
- In `desk_page`:
  - **Start** calls `self.extend.listen(saved.listener())` after a successful `start`.
  - **`Action::Listen(at)`** calls `self.extend.listen(at)`, which also saves.
  - **While running**, each frame sets `panel.listener = state.listener` and passes `state.no_sound`. Otherwise `no_sound` is `&[]`.
- `Panel::open` reads `saved.listener()`, and `Panel::saved` writes `listener`.
- Removing the listener's box (Tirar) sets `listener = None`. The Replan this causes clears it everywhere (Task 2).
- The page's member list shows one row per box, this computer first, as `name` + `t!(" (this computer)", " (este computador)")`.
- Each row has a radio-like toggle `t!("Listen here", "Ouvir aqui")`. Clicking the marked one returns `Action::Listen(None)`; clicking another returns `Action::Listen(Some(host))`.
- Rows keep "Tirar" for the others.
- A row with a reason shows `tf!("No sound: {why}", "Sem som: {why}")` as a caption.
- Under the list, one caption: `t!("The computer marked Listen here plays the sound of all the others while the desk is on. Each one keeps playing its own sound too.", "O computador marcado em Ouvir aqui toca o som de todos os outros enquanto a Mesa está ligada. Cada um continua tocando o próprio som também.")`
- Gallery:
  - `desk` gets a listener marked on this computer;
  - `desk-running` gets one member with `no_sound` "needs macOS 13" / "precisa do macOS 13".

- [ ] **Step 4: Run and watch them pass**

Run: `cargo test -p rdesk-client --features host --lib`, then `RDESK_GALLERY=desk cargo test -p rdesk-client --features host --lib ui_gallery -- --ignored`
Expected: PASS. Open `target/ui-gallery/desk-pt-dark-small.png` and `desk-running-pt-dark-small.png` and check:
- the rows and the radio;
- the reason caption;
- no text clipped at the small size.

- [ ] **Step 5: Commit.** Message: "The Mesa page marks which computer listens: Ouvir aqui on each one, saved with the arrangement, changed for the whole group, and why a computer sends no sound".

---

### Task 5: A Mac sends its sound (ScreenCaptureKit)

**Files:**
- Modify: `crates/host/Cargo.toml`. Under `[target.'cfg(target_os = "macos")'.dependencies]`, add `objc2-screen-capture-kit = "0.3"` and `objc2-core-media = "0.3"`. Add `objc2`, `objc2-foundation`, `block2` and `dispatch2` only as needed, at the versions already in `Cargo.lock`.
- Modify: `crates/host/src/audio.rs`. Add `#[cfg(target_os = "macos")] mod mac;` or an inline `capture`, and the macOS `why_not`.
- Modify: `crates/rdesk/build.rs`. On a macOS target: `cargo:rustc-link-arg-bins=-Wl,-weak_framework,ScreenCaptureKit`.
- Modify: `.github/workflows/ci.yml` and `.github/workflows/release.yml` (macOS jobs). Add the weak-link check below.
- Modify: `docs/RELEASE.md`. One line: as a host, the Mac sends its sound from macOS 13, with the same Screen Recording permission.

**Interfaces:**
- Consumes: `Encoder`, `to_stereo`, `Resampler`, `QUEUE`, `why_not` (Task 1).
- Produces:
  - `fn macos_at_least(version: &str, major: u32) -> bool`, pure;
  - `why_not()` on macOS: `Some(t!("needs macOS 13", "precisa do macOS 13"))` below 13, else `None`.

- [ ] **Step 1: Write the failing test** (`#[cfg(target_os = "macos")]` module in `audio.rs`, plus the pure function tested on every OS):
```rust
#[test] fn the_mac_version_is_read() {
    assert!(!macos_at_least("12.7.4", 13));
    assert!(macos_at_least("13.0", 13));
    assert!(macos_at_least("15.1.1", 13));
    assert!(!macos_at_least("", 13));
}
```

- [ ] **Step 2: Run and watch it fail.** Run: `cargo test -p rdesk-host --lib audio`. Expected: compile error (no `macos_at_least`).

- [ ] **Step 3: Implement.**
- `macos_at_least` parses the major number.
- The running version comes from `sysctl kern.osproductversion` via `libc::sysctlbyname`, or from `NSProcessInfo::operatingSystemVersion`.
- The macOS `capture(tx, ready)`:
  - Gets `SCShareableContent` (completion handler into a std channel, 5 s timeout, then error `t!("could not reach the screen to take its sound", "não foi possível chegar à tela para pegar o som")`).
  - Builds an `SCContentFilter` with the first display, excluding no windows.
  - Builds an `SCStreamConfiguration`: `capturesAudio = true`, `sampleRate = 48000`, `channelCount = 2`, `excludesCurrentProcessAudio = true`, width/height 2, `minimumFrameInterval` 1 s.
  - Adds an `SCStreamOutput` object (`define_class!`) for `SCStreamOutputType::Audio` only, on its own dispatch queue.
  - Starts capture, then sends `Ok(())` on `ready`.
  - Each audio `CMSampleBuffer` goes through `CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer` into f32 samples. Planar buffers are interleaved, and the format comes from the buffer's `AudioStreamBasicDescription`. The samples go through `to_stereo`, then `Resampler` to `RATE`, then `Encoder`, then `tx.try_send` (dropping when full).
  - Stops the capture when `tx.is_closed()`, checked every 200 ms as the Windows loop does.
  - The `SCStream` stays alive on the capture thread.

- [ ] **Step 4: Weak-link check in CI.** In the macOS job of `ci.yml`, after the tests, add:
```yaml
- name: ScreenCaptureKit is weak-linked (the app opens on macOS 11 and 12)
  if: runner.os == 'macOS'
  run: |
    cargo build -p rdesk --bin rdesk
    otool -l target/debug/rdesk | grep -B2 -A3 ScreenCaptureKit | grep -q LC_LOAD_WEAK_DYLIB
```
Add the same check against the release binary in `release.yml`'s macOS build, before packaging.

- [ ] **Step 5: Verify.** Local (Windows): run `cargo test -p rdesk-host --lib audio` and `cargo clippy --workspace --all-targets -- -D warnings`. Expected: PASS. macOS compiles only in CI: push the branch only with the person's OK. Expected: macOS job green, including the weak-link step. If the step fails (the framework still loads strongly), find what links it strongly (`otool -l`, the crates' `#[link]` attributes) and fix it so the binary's load command is weak. Record the fix as a ruling in the ledger, and keep the check as written.

- [ ] **Step 6: Commit.** Message: "A Mac sends its sound from macOS 13 through ScreenCaptureKit, with the Screen Recording permission it already asks for; the framework is weak-linked so the app still opens on macOS 11 and 12".

---

### Task 6: A Linux computer sends its sound (PulseAudio)

**Files:**
- Modify: `crates/host/Cargo.toml`. Under `[target.'cfg(target_os = "linux")'.dependencies]`, add `libpulse-binding` and `libpulse-simple-binding` (current releases, `optional = true`) and add them to the `screen` feature.
- Modify: `crates/host/src/audio.rs`. Add `#[cfg(all(target_os = "linux", desktop))]` capture and the Linux `why_not`.
- Modify: `.github/workflows/ci.yml` and `.github/workflows/release.yml`. Add `libpulse-dev` to the apt lists; the `.deb` keeps `depends = "$auto"`, which picks up `libpulse0`.
- Modify: `docs/RELEASE.md`. One line: Linux sends its sound through PulseAudio or PipeWire's PulseAudio service.
- Modify: the Docker `linux-test.sh` (scratchpad; not in the repo). Add `libpulse-dev pulseaudio`.

**Interfaces:**
- Consumes: `Encoder`, `QUEUE`, `why_not` (Task 1).
- Produces: `fn sound_server(pulse_server: Option<&std::ffi::OsStr>, runtime_dir: Option<&std::path::Path>) -> bool`, pure. It is true when `PULSE_SERVER` is set, or `<runtime_dir>/pulse/native` exists.

- [ ] **Step 1: Write the failing tests**
```rust
#[test] fn a_sound_server_is_found() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!sound_server(None, Some(dir.path())));
    std::fs::create_dir_all(dir.path().join("pulse")).unwrap();
    std::fs::write(dir.path().join("pulse/native"), b"").unwrap();
    assert!(sound_server(None, Some(dir.path())));
    assert!(sound_server(Some("tcp:localhost".as_ref()), None));
    assert!(!sound_server(None, None));
}
#[test] #[ignore = "needs a PulseAudio server (Docker: pulseaudio -D with a null sink)"]
fn linux_sends_what_the_speakers_play() {
    let mut rx = start().unwrap();
    assert!(rx.blocking_recv().is_some());
}
```

- [ ] **Step 2: Run and watch them fail (Docker).** Run: `linux-test.sh "cargo test -p rdesk-host --lib audio"`. Expected: compile error (no `sound_server`).

- [ ] **Step 3: Implement.**
- `why_not()` on Linux: `Some(t!("no sound server", "sem servidor de som"))` unless `sound_server(env PULSE_SERVER, env XDG_RUNTIME_DIR)`.
- The `capture`:
  - opens `psimple::Simple::new(None, "rdesk", Direction::Record, Some("@DEFAULT_MONITOR@"), "rdesk sound", &Spec { format: Format::F32le, channels: 2, rate: 48_000 }, None, Some(&BufferAttr { fragsize: 20 ms in bytes, ..max }))`;
  - sends `Ok(())` on `ready`;
  - loops reading 20 ms (3840 bytes) into f32, then `Encoder`, then `tx.try_send`;
  - returns when `tx.is_closed()` or a read fails.

  No resampling is needed: PulseAudio converts to the requested spec.

- [ ] **Step 4: Verify (Docker).** Run `linux-test.sh` with:
  - `cargo test -p rdesk-host --lib audio`;
  - `pulseaudio -D --exit-idle-time=-1 && pactl load-module module-null-sink && cargo test -p rdesk-host --lib audio -- --ignored linux_sends`;
  - `cargo clippy --workspace --all-targets -- -D warnings`;
  - `cargo test --workspace --no-fail-fast` (background).

  Expected: all pass. The ignored test receives a packet from the null sink's monitor.

- [ ] **Step 5: Commit.** Message: "A Linux computer sends its sound through PulseAudio, or PipeWire's PulseAudio service, from the monitor of its default output".

---

## Final checks (after Task 6)

- On Windows, run `cargo test --workspace --features rdesk-client/host` and `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check`. Expected: all green.
- In Docker (Linux), run the same workspace tests and clippy. Expected: all green.
- macOS runs only in CI, and pushing needs the person's OK. Ask before pushing the branch.
- Manual checks go to `docs/superpowers/pendencias-teclado-mouse.md`, under a new "Som na Mesa" heading:
  - Mac → Casa, the case that motivated this;
  - Linux 22.04 (PulseAudio) → Casa;
  - Linux 24.04 (PipeWire) → Casa;
  - Casa → Mac;
  - a Mac on macOS 12 showing "precisa do macOS 13";
  - a viewer window to the Mac now playing its sound.
