# Grupo de teclado e mouse, plano 4: a captura no Linux (X11 e Wayland) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A Linux computer can lead the keyboard-and-mouse group, as Windows and macOS already do. Its physical keyboard and mouse are taken behind the existing `extend::capture::Capture` trait, on X11 (Mint/Cinnamon, the "Ubuntu on Xorg" session) and on Wayland where the desktop offers the InputCapture portal (GNOME 45+: Ubuntu 24.04, Debian 13).

**Architecture:** Two new captures, both behind `extend::capture`:
- `capture/x11.rs`. At home it watches XInput2 raw events, so it sees every physical touch and every push against an edge; input from XTEST devices (rdesk's host, xdotool) is skipped. While away it holds the X keyboard and pointer grabs and hides the pointer with XFIXES.
- `capture/wayland.rs`. It uses an InputCapture portal session (ashpd) on its own thread. The compositor itself holds the input while away and hands it over through libei (the `reis` crate). The capture puts pointer barriers on the outer edges of this computer's screens; an activation is the push against the edge.

`capture/linux.rs` picks one of the two by session type.

What changes elsewhere:
- **Host:** it tells the app when another computer's group pointer is on this computer.
- **Trait:** a new `crossable` call takes the Wayland barriers away while that is so. Otherwise the injected pointer would hit a barrier and take the lead.
- **Coordinator:** a new `Local::Unavailable`, for a capture that started but was refused afterwards (the portal's dialog).

**Tech Stack:**
- Rust 2024.
- Crates:
  - `x11rb` 0.13 (already in the tree through the host), with features `xinput`, `xfixes`, `randr`, `xtest`;
  - `ashpd` 0.14 with `input_capture`, on the same `async-io` runtime the host uses;
  - `reis` 0.7 (new: a pure-Rust libei).
- winit's `PhysicalKeyExtScancode` maps evdev key codes.

**Spec:** `docs/superpowers/specs/2026-12-15-teclado-mouse-compartilhado-design.md`, sections *Restrições por sistema*, *Não objetivos* (Wayland without the portal only receives), *Quem manda*, *Segurança das teclas*, *Riscos*. Plans 1–3 are on main. Plan 3 is `docs/superpowers/plans/2026-12-15-grupo-3-captura-windows-mac.md`; its `capture/decode.rs`, `windows.rs` and `macos.rs` are the models for this one.

## Global Constraints

- **No input is taken while no group runs.** Grabs, XInput2 selections and portal sessions exist only between `Capture::start` and `Capture::stop`. `open()`, `available()`, `ready()` and `screens()` grab nothing and start no portal session.
- **This computer's own input is never blocked.**
  - `stop()` always gives the input back: the X grabs are released and the pointer shown; the portal activation is released and the session closed.
  - A failed grab releases whatever half of it succeeded.
- **Injected input is not a touch.**
  - X11: raw events whose `sourceid` is an XTEST slave device never reach the sink.
  - Wayland: while another computer's group pointer is here (`crossable(false)`), the capture has no barriers.
- **Event handling calls the sink and returns:** no blocking I/O inside it besides the X round trip that reads the pointer.
- **Coordinates are the ones the pointer moves in:**
  - X11: root-window pixels (RandR monitors);
  - Wayland: the portal's zones (logical pixels).
- **New crate: `reis` 0.7 only.**
  - `x11rb` becomes a direct client dependency for `cfg(target_os = "linux")`, version 0.13 as in the host.
  - `ashpd` 0.14 is added to the client with `default-features = false, features = ["async-io", "input_capture"]`. It is `async-io` like the host's, because the two sets of ashpd features unify in one binary.
- **Texts in English and Portuguese** with `t!` / `tf!`, like the rest of the app.
- **Commits:** no `Co-Authored-By` trailer. They are signed via 1Password; if signing fails, ask the person to unlock it, never bypass.
- **Checks:**
  - `cargo clippy --workspace --all-targets -- -D warnings` stays clean on Windows and in the Ubuntu 22.04 Docker run (see Execution notes);
  - client UI tests need `--features host`;
  - Linux builds and tests run in Docker on this Windows machine.
- **Pushing the branch** (for the CI Linux and macOS jobs) is a side effect: ask the person before the first push, and push only the plan's branch.

## Review Focus

1. **Another computer's pointer, driven here on Wayland, reaching this computer's edge.** Expected: it must not count as a touch here, and the lead stays where it is. `crossable(false)` takes the barriers away while the host reports the group pointer here (Task 1 `the_host_says_when_the_group_pointer_is_here`, Task 2 `a_pointer_driven_here_makes_the_edges_uncrossable`).
2. **The portal's dialog refused or closed, or the portal session ending later.** Expected: the group keeps running, this computer only receives, the person reads why, and a pointer that was away comes home (Task 2 `an_unavailable_capture_brings_the_pointer_home_and_says_so`; Task 5 sends it).
3. **On X11, another program holds the keyboard at the crossing** (an open menu, a screen locker). Expected: the pointer comes home with the notice, and nothing stays grabbed (Task 4 `grabbing_while_another_program_holds_the_keyboard_brings_the_pointer_home`).
4. **On X11, rdesk's own host typing here (XTEST) while a group runs.** Expected: it never takes the lead from the computer driving it (Task 4 `injected_input_is_not_a_touch`).
5. **Monitors or zones changed while the group runs.** Expected: the edges follow the new screens.
   - Task 3 `barriers_cover_only_the_open_sides`: the barriers are rebuilt from the zones.
   - X11 re-reads RandR on its screen-change event.
   - The driver's 2 s tick from plan 3 picks either up.

---

## File Structure

- **Create:**
  - `crates/client/src/extend/capture/linux.rs`: the session-type choice between X11 and Wayland (`cfg(target_os = "linux")`).
  - `crates/client/src/extend/capture/x11.rs`.
  - `crates/client/src/extend/capture/wayland.rs`.
- **Modify:**
  - `crates/client/src/extend/capture/mod.rs`:
    - `available()` is true on Linux;
    - the Linux dispatch;
    - `Capture::crossable` with a default that does nothing;
    - `FakeCall::Crossable`.
  - `crates/client/src/extend/capture/decode.rs`: Linux readings (pure, tested everywhere).
  - `crates/client/src/keys.rs`: `from_evdev`.
  - `crates/client/src/extend/coordinator.rs`: `Local::Unavailable`.
  - `crates/client/src/extend/driver.rs`: `Running::pointer_here`, which calls `capture.crossable`.
  - `crates/client/src/app/extend.rs`, `app/mod.rs`, `app/host_page.rs`: `Here.pointer_here` from the host's status.
  - `crates/host/src/control.rs`, `crates/host/src/session.rs`: `HostStatus.group_pointer_here`.
  - `crates/client/Cargo.toml`: Linux dependencies.
  - `.github/workflows/ci.yml`: the X11 capture tests under Xvfb.
- **Test:** `crates/client/tests/extend.rs` (its real host and fake capture).

---

### Task 1: The host says when another computer's group pointer is on this one

**Files:**
- Modify: `crates/host/src/control.rs`, `crates/host/src/session.rs`
- Test: `crates/client/tests/extend.rs`

**Interfaces:**
- Produces:
  - `HostStatus.group_pointer_here: bool`, marked `#[serde(default)]`: the status also crosses the service pipe.
  - `Reporter::group_pointer(&self, here: bool)`.
  - Task 2 reads the field.

- [ ] **Step 1: Write the failing test.** In `a_group_crosses_to_a_real_host_and_back`, add assertions at two points:
  - after the first crossing has entered B (where the test already sees B's pointer move): `assert!(until(Duration::from_secs(5), || host.status().group_pointer_here).await);`
  - after the pointer is back home (after the existing return check): `assert!(until(Duration::from_secs(5), || !host.status().group_pointer_here).await);`

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -p rdesk-client --features host --test extend`
Expected: compile error, no field `group_pointer_here`.

- [ ] **Step 3: Implement.**
  - Add the field with its doc: "Another computer of a keyboard-and-mouse group drives this computer's pointer now".
  - Add `Reporter::group_pointer`, which updates it only when it changes, so there is no repaint for every input.
  - In `session.rs`, for group sessions:
    - `ExtClient::EnterAt` sets it `true`;
    - an incoming `InputEvent::ReleaseAll` sets it `false`: the leader sends one whenever its pointer leaves this computer;
    - the session's end (where it already injects `ReleaseAll`) sets it `false`.

- [ ] **Step 4: Run it to verify it passes**

Run: `cargo test -p rdesk-client --features host --test extend`
Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "The host says when another computer of the group drives its pointer"`

---

### Task 2: A capture refused after it started, and edges that may not be crossed while another computer drives this one

**Files:**
- Modify:
  - `crates/client/src/extend/coordinator.rs`, `capture/mod.rs`, `driver.rs`;
  - `crates/client/src/app/extend.rs`, `app/mod.rs`, `app/host_page.rs`.
- Test: `coordinator.rs` tests, `crates/client/tests/extend.rs`

**Interfaces:**
- Consumes: `HostStatus.group_pointer_here` (Task 1).
- Produces:
  - `Local::Unavailable`: the capture can never send input again (the portal refused).
  - `Capture::crossable(&self, on: bool) {}`, a trait method with a default empty body: whether a push at this computer's edges may be taken as the person here (`false` while another computer's group pointer is on this one).
  - `FakeCall::Crossable(bool)`.
  - `Running::pointer_here(&self, here: bool)`.
  - `Here.pointer_here: bool`.
  - `HostPage::group_pointer_here(&self) -> bool`.

- [ ] **Step 1: Write the failing tests.** In `coordinator.rs` tests (helpers `coordinator()` and `away()` exist):

```rust
#[test]
fn an_unavailable_capture_brings_the_pointer_home_and_says_so() {
    let mut c = away();
    let (_, outs) = c.local(Local::Unavailable);
    assert_eq!(outs[..3], [Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)]);
    assert!(matches!(&outs[3], Notice(t) if t.contains("only receives")));
    assert_eq!(c.where_(), Where::Home);
}

#[test]
fn an_unavailable_capture_at_home_says_so_and_takes_no_lead() {
    let mut c = coordinator();
    let (_, outs) = c.local(Local::Unavailable);
    assert!(matches!(&outs[..], [Notice(t)] if t.contains("only receives")));
}
```

In `tests/extend.rs`, after the first `driver::start` with the fake (the English notice text is fine: tests run in English):

```rust
// a_pointer_driven_here_makes_the_edges_uncrossable
running.pointer_here(true);
assert!(until(Duration::from_secs(5), || fake.calls().contains(&FakeCall::Crossable(false))).await);
running.pointer_here(false);
assert!(until(Duration::from_secs(5), || fake.calls().contains(&FakeCall::Crossable(true))).await);
```

- [ ] **Step 2: Run them to verify they fail**

Run: `cargo test -p rdesk-client --lib extend::coordinator` and `cargo test -p rdesk-client --features host --test extend`
Expected: compile errors (`Unavailable`, `pointer_here`, `Crossable`).

- [ ] **Step 3: Implement.**
  - **Coordinator.** `Unavailable` is handled before the "whoever is touched leads" step, like `Lost`: it brings the pointer home if it is away, then adds the notice `t!("This computer only receives in the keyboard-and-mouse group: its desktop did not let rdesk take the keyboard and mouse.", "Este computador só recebe no grupo de teclado e mouse: a área de trabalho não deixou o rdesk usar o teclado e o mouse.")`. It never announces a lead.
  - **Driver.** `Running::pointer_here` sends `Ev::PointerHere(bool)`; the driver calls `capture.crossable(!here)` only when the value changes.
  - **App.** `Here.pointer_here` comes from `HostPage::group_pointer_here()`, read from the reporter's snapshot like `group_sessions()`. `Extend::poll` passes it to the running group every poll (the driver drops repeats).
  - **Fake.** It records `Crossable`.

- [ ] **Step 4: Run them to verify they pass**

Run: the two commands of Step 2, then `cargo test -p rdesk-client --features host`
Expected: PASS.

- [ ] **Step 5: Commit** — `git commit -m "A capture the desktop refused leaves the computer receiving, and its edges wait while another computer drives it"`

---

### Task 3: Linux readings, pure and tested everywhere

**Files:**
- Modify: `crates/client/src/extend/capture/decode.rs`, `crates/client/src/keys.rs`

**Interfaces:**
- Produces (all in `decode`, except `keys::from_evdev`):
  - `x_button(detail: u8, down: bool) -> Option<Local>`: core and XInput2 button numbers:
    - 1 Left, 2 Middle, 3 Right, 8 Back, 9 Forward;
    - presses of 4/5/6/7 are one notch of scroll up/down/left/right;
    - their releases, and other numbers, give `None`.
  - `evdev_button(code: u32, down: bool) -> Option<Local>`: `BTN_LEFT` 0x110, `BTN_RIGHT` 0x111, `BTN_MIDDLE` 0x112, `BTN_SIDE` 0x113 → Back, `BTN_EXTRA` 0x114 → Forward.
  - `x_locks(mask: u32) -> (bool, bool)`: Caps Lock is `LockMask` 0x2 and Num Lock is `Mod2Mask` 0x10. The same bits serve X's pointer mask and libei's `locked` modifiers.
  - `raw_xy(mask: &[u32], values: &[(i32, u32)]) -> (f64, f64)`:
    - reads valuators 0 and 1 from an XInput2 raw event;
    - `values` are the set bits' `Fp3232` (integral, fraction) in order;
    - a missing axis is 0.
  - `struct Carry` (with `Default`) and `Carry::take(&mut self, dx: f64, dy: f64) -> (i32, i32)`: whole pixels, truncated toward zero, the rest kept for the next move.
  - `ei_scroll_discrete(dx: i32, dy: i32) -> Local`: libei gives 120 per notch with positive meaning down/right; `Local::Scroll` dy is positive up.
  - `ei_scroll(dx: f32, dy: f32) -> Local`: smooth scroll in pixels, `SCROLL_PX = 15.0` a notch.
  - `barriers(zones: &[ScreenRect]) -> Vec<(Side, (i32, i32, i32, i32))>`: portal barrier lines on every outer stretch of every zone's sides.
    - Left `(x, y0, x, y1)`, Right `(x + w, y0, x + w, y1)`, Top `(x0, y, x1, y)`, Bottom `(x0, y + h, x1, y + h)`, with inclusive ends.
    - A side touching another zone keeps only its stretches that touch none.
    - The order: by zone, then Left, Right, Top, Bottom, then stretches ascending.
    - Barrier id is index + 1.
  - `edge_at(barriers: &[(Side, (i32, i32, i32, i32))], id: u32, at: (f32, f32)) -> Option<(Side, i32, i32)>`: the side of barrier `id` and the cursor rounded onto this computer's side of the line, clamped to the stretch.
  - `wayland_session(forced: Option<&str>, session_type: Option<&str>, display: Option<&str>) -> bool`: the host's rule (`crates/host/src/wayland.rs` `active()`):
    - `RDESK_WAYLAND` "0" or "1" wins;
    - otherwise `XDG_SESSION_TYPE == "wayland"` or a non-empty `WAYLAND_DISPLAY`.
  - `#[cfg(target_os = "linux")] keys::from_evdev(code: u32) -> Option<Key>`: winit's `PhysicalKey::from_scancode` takes the evdev code on Linux; an X keycode is evdev + 8.

- [ ] **Step 1: Write the failing tests** in `decode.rs` tests (`ONE` exists: 1920×1080 at 0,0):

```rust
#[test]
fn x_buttons_and_wheel_notches() {
    assert_eq!(x_button(1, true), Some(Local::Button { button: MouseButton::Left, down: true }));
    assert_eq!(x_button(3, false), Some(Local::Button { button: MouseButton::Right, down: false }));
    assert_eq!(x_button(9, true), Some(Local::Button { button: MouseButton::Forward, down: true }));
    assert_eq!(x_button(4, true), Some(Local::Scroll { dx: 0.0, dy: 1.0 }));
    assert_eq!(x_button(5, true), Some(Local::Scroll { dx: 0.0, dy: -1.0 }));
    assert_eq!(x_button(6, true), Some(Local::Scroll { dx: -1.0, dy: 0.0 }));
    assert_eq!(x_button(4, false), None);
    assert_eq!(x_button(12, true), None);
}

#[test]
fn evdev_buttons() {
    assert_eq!(evdev_button(0x110, true), Some(Local::Button { button: MouseButton::Left, down: true }));
    assert_eq!(evdev_button(0x112, false), Some(Local::Button { button: MouseButton::Middle, down: false }));
    assert_eq!(evdev_button(0x113, true), Some(Local::Button { button: MouseButton::Back, down: true }));
    assert_eq!(evdev_button(0x120, true), None);
}

#[test]
fn lock_bits() {
    assert_eq!(x_locks(0x2), (true, false));
    assert_eq!(x_locks(0x10 | 0x1), (false, true));
}

#[test]
fn raw_valuators_x_and_y() {
    assert_eq!(raw_xy(&[0b11], &[(3, 0x8000_0000), (-2, 0)]), (3.5, -2.0));
    assert_eq!(raw_xy(&[0b10], &[(4, 0)]), (0.0, 4.0));
    assert_eq!(raw_xy(&[0b101], &[(1, 0), (9, 0)]), (1.0, 0.0));
}

#[test]
fn fractions_of_a_pixel_add_up() {
    let mut c = Carry::default();
    assert_eq!(c.take(0.4, 0.0), (0, 0));
    assert_eq!(c.take(0.4, 0.0), (0, 0));
    assert_eq!(c.take(0.4, -1.5), (1, -1));
    assert_eq!(c.take(0.0, -0.5), (0, -1));
}

#[test]
fn libei_scrolls() {
    assert_eq!(ei_scroll_discrete(0, 120), Local::Scroll { dx: 0.0, dy: -1.0 });
    assert_eq!(ei_scroll_discrete(-240, 0), Local::Scroll { dx: -2.0, dy: 0.0 });
    assert_eq!(ei_scroll(0.0, -30.0), Local::Scroll { dx: 0.0, dy: 2.0 });
}

#[test]
fn barriers_cover_only_the_open_sides() {
    assert_eq!(
        barriers(&ONE),
        vec![
            (Side::Left, (0, 0, 0, 1079)),
            (Side::Right, (1920, 0, 1920, 1079)),
            (Side::Top, (0, 0, 1919, 0)),
            (Side::Bottom, (0, 1080, 1919, 1080)),
        ]
    );
    // A bigger screen with a smaller one at its right: only the open stretch of the shared side.
    let two = [ScreenRect { x: 0, y: 0, w: 2560, h: 1440 }, ScreenRect { x: 2560, y: 0, w: 1920, h: 1080 }];
    let b = barriers(&two);
    assert!(b.contains(&(Side::Right, (2560, 1080, 2560, 1439))));
    assert!(!b.iter().any(|(s, (x, y0, ..))| *s == Side::Left && *x == 2560 && *y0 == 0));
    assert!(b.contains(&(Side::Right, (4480, 0, 4480, 1079))));
}

#[test]
fn an_activation_is_a_push_at_that_side() {
    let b = barriers(&ONE);
    assert_eq!(edge_at(&b, 2, (1920.4, 500.6)), Some((Side::Right, 1919, 501)));
    assert_eq!(edge_at(&b, 1, (-0.2, 10.0)), Some((Side::Left, 0, 10)));
    assert_eq!(edge_at(&b, 9, (5.0, 5.0)), None);
}

#[test]
fn which_session_is_wayland() {
    assert!(wayland_session(None, Some("wayland"), None));
    assert!(wayland_session(None, Some("x11"), Some("wayland-0")));
    assert!(!wayland_session(None, Some("x11"), None));
    assert!(!wayland_session(Some("0"), Some("wayland"), Some("wayland-0")));
    assert!(wayland_session(Some("1"), Some("x11"), None));
}
```

In `keys.rs` tests:

```rust
#[cfg(target_os = "linux")]
#[test]
fn evdev_key_codes() {
    assert_eq!(from_evdev(30), Some(Key::KeyA));
    assert_eq!(from_evdev(1), Some(Key::Escape));
    assert_eq!(from_evdev(125), Some(Key::MetaLeft));
    assert_eq!(from_evdev(97), Some(Key::ControlRight));
    assert_eq!(from_evdev(105), Some(Key::ArrowLeft));
}
```

- [ ] **Step 2: Run them to verify they fail**

Run: `cargo test -p rdesk-client --lib extend::capture::decode`
Expected: compile errors for the missing functions.

- [ ] **Step 3: Implement the functions** with the signatures above. For `barriers`, take each side's whole interval and subtract every other zone's interval that lies on the same line, touching from the other side. Keep the remaining stretches.

- [ ] **Step 4: Run them to verify they pass**

Run: `cargo test -p rdesk-client --lib extend::capture::decode` (Windows), then in Docker `cargo test -p rdesk-client --lib keys` (see Execution notes).
Expected: PASS; the Docker run lists `evdev_key_codes ... ok`.

- [ ] **Step 5: Commit** — `git commit -m "Reading Linux input the same way: X and evdev buttons, lock bits, raw valuators, libei scrolls and the portal's edges"`

---

### Task 4: X11: this computer's keyboard and mouse taken for the group

**Files:**
- Create: `crates/client/src/extend/capture/linux.rs`, `crates/client/src/extend/capture/x11.rs`
- Modify:
  - `crates/client/src/extend/capture/mod.rs`;
  - `crates/client/Cargo.toml`: `[target.'cfg(target_os = "linux")'.dependencies] x11rb = { version = "0.13", features = ["xinput", "xfixes", "randr", "xtest"] }`;
  - `.github/workflows/ci.yml`.

**Interfaces:**
- Consumes:
  - from Task 3: `x_button`, `x_locks`, `raw_xy`, `Carry`, `wayland_session`, `keys::from_evdev`;
  - from plan 3: `decode::edge`, `decode::park_point`;
  - from Task 2: `Local::Lost` and the sink.
- Produces:
  - `linux::{screens, ready, open}`, used as `platform` by `mod.rs`.
  - Until Task 5, the Wayland path of `linux::open` returns the not-available error.
  - `ready()` is always `Ok`: the portal asks at start.
  - `available()` is true on Linux too.

The design, decided here:
- **One `RustConnection`** in an `Arc`, shared by the capture thread "rdesk-capture" (a `wait_for_event` loop) and the trait methods. x11rb connections are `Sync`, so `grab`, `warp` and `locks` send their requests on the caller's thread.
- **`stop`** sends a `ClientMessage` to a 1×1 `InputOnly` window the capture creates, so the loop wakes and ends; then it joins.
- **At home**, the capture selects on the root window:
  - `XI_RawMotion`, `XI_RawKeyPress`, `XI_RawKeyRelease`, `XI_RawButtonPress`, `XI_RawButtonRelease` for all master devices;
  - `XI_HierarchyChanged`;
  - RandR's screen-change notify.

  It keeps the set of XTEST slave ids (devices whose name contains "XTEST", from `XIQueryDevice`, listed again on a hierarchy change) and skips raw events from them. For each physical event:
  - raw key: `keys::from_evdev(detail - 8)` → `Key`;
  - raw button: `x_button`;
  - raw motion:
    - `raw_xy` through `Carry` → `Motion`;
    - then a `QueryPointer` round trip for where the pointer is now;
    - then `decode::edge(screens, at, sign(dx), sign(dy))` → `Edge`.
  - X clips the pointer, but raw deltas are not clipped, so a pointer resting on the edge still crosses.
  - Verdicts at home are ignored: X has already delivered the event.
- **`grab(true)`:**
  - `GrabPointer` on root (owner_events false, async modes, no confine), then `GrabKeyboard` (async).
  - If either reply is not `Success`, it ungrabs what it took and calls the sink with `Local::Lost`; the pointer comes home with the notice.
  - Otherwise it hides the pointer (`XFixesHideCursor`, balanced by a `hidden` flag), parks it at `park_point` and warps it there.
- **While grabbed**, raw events are ignored. Core events from the grab carry the input:
  - `MotionNotify`: `(root_x, root_y) - park`, then a warp back to the park point. The warp's own `MotionNotify` lands on the park point and gives zero, which is skipped;
  - `KeyPress` / `KeyRelease`: `keys::from_evdev(detail - 8)`;
  - `ButtonPress` / `ButtonRelease`: `x_button`.
- **`grab(false)`:** `UngrabKeyboard`, `UngrabPointer`, `XFixesShowCursor` if hidden.
- **`warp`:** `WarpPointer` on root.
- **`locks`:** `x_locks` of the `QueryPointer` reply's mask.
- **`screens()`:** RandR `GetMonitors` on a fresh connection, or empty without a display. The running capture's copy is refreshed on the screen-change notify.
- **`open()`** fails with a reason when:
  - there is no X display: `t!("no X display", "nenhuma tela X")`;
  - XInput is older than 2.2;
  - XFIXES is missing.
- **One capture at a time:** an `ACTIVE` static like `windows.rs`.

The tests are `#[ignore = "needs an X server: run under xvfb-run, see the plan's execution notes"]`, take turns through a `SERIAL` mutex, and use a second x11rb connection to act as another program.

- [ ] **Step 1: Write the failing tests** in `x11.rs`:
  - `screens_are_the_monitors`: under `xvfb-run -s "-screen 0 1920x1080x24"`, `screens()` contains `ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }`.
  - `injected_input_is_not_a_touch`:
    - start with a sink that records into a `Mutex<Vec<Local>>`;
    - from the second connection, `xtest_fake_input` a motion and a key press and release (keycode 38, "a"), then flush;
    - sleep 300 ms;
    - assert nothing was recorded; stop.
  - `one_capture_at_a_time_and_stopping_frees_it`: as in `windows.rs`.
  - `grabbing_while_another_program_holds_the_keyboard_brings_the_pointer_home`:
    - the second connection `GrabKeyboard`s root;
    - start, then `grab(true)`;
    - assert the sink got `Local::Lost`, and that the second connection can still `GrabPointer` (`Success`): nothing stayed grabbed by the capture.
  - `stopping_while_grabbed_gives_the_input_back`: start, `grab(true)`, stop; the second connection's `GrabPointer` and `GrabKeyboard` both reply `Success`.

- [ ] **Step 2: Run them to verify they fail.** In Docker, run `xvfb-run -a -s "-screen 0 1920x1080x24" cargo test -p rdesk-client --lib extend::capture::x11 -- --ignored --test-threads=1`.
Expected: compile errors (no `x11` module items).

- [ ] **Step 3: Implement** `linux.rs`, `x11.rs` and the `mod.rs` dispatch as described above:
  - `#[cfg(target_os = "linux")] mod linux; use linux as platform;`;
  - the stub's cfg becomes `not(any(windows, target_os = "macos", target_os = "linux"))`;
  - `available()` includes Linux.

  `linux.rs` picks by `decode::wayland_session(env RDESK_WAYLAND, XDG_SESSION_TYPE, WAYLAND_DISPLAY)`. Under XWayland a `DISPLAY` exists but sees only X programs' input, so a Wayland session never takes the X11 path.

- [ ] **Step 4: Run them to verify they pass.** Run the Docker command of Step 2, then in Docker `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test -p rdesk-client --lib`; on Windows `cargo clippy --workspace --all-targets -- -D warnings`.
Expected: 5 passed under Xvfb; clippy clean on both; Linux lib tests pass.

  Then prove the injected-input test can fail: drop the XTEST check, run it, see it FAIL, and restore it. Write this down in the ledger as the RED evidence: both paths of the platform code were written in Step 3.

- [ ] **Step 5: Add the CI step** in `.github/workflows/ci.yml`, right after `cargo test --workspace`:

```yaml
      # The X11 capture against a real X server: injected input is never a touch.
      - name: X11 capture under Xvfb (Linux)
        if: runner.os == 'Linux'
        run: |
          sudo apt-get install -y xvfb
          xvfb-run -a -s "-screen 0 1920x1080x24" cargo test -p rdesk-client --lib extend::capture::x11 -- --ignored --test-threads=1
```

- [ ] **Step 6: Commit** — `git commit -m "Linux on X11: this computer's keyboard and mouse taken for the group, what XTEST types never counting as a touch"`

---

### Task 5: Wayland: the InputCapture portal and libei

**Files:**
- Create: `crates/client/src/extend/capture/wayland.rs`
- Modify:
  - `crates/client/src/extend/capture/linux.rs`;
  - `crates/client/Cargo.toml`, Linux section:
    - `ashpd = { version = "0.14", default-features = false, features = ["async-io", "input_capture"] }`;
    - `reis = { version = "0.7", features = ["tokio"] }`. Check that this feature is the one that gives `ei::Context::handshake_tokio`; if reis names it otherwise, use that name and ledger it.

**Interfaces:**
- Consumes:
  - from Task 3: `barriers`, `edge_at`, `Carry`, `evdev_button`, `ei_scroll`, `ei_scroll_discrete`, `x_locks`, `keys::from_evdev`;
  - from Task 2: `Local::Unavailable`, `Capture::crossable`.
- Produces:
  - `wayland::{open, screens}`, used by `linux.rs` for Wayland sessions.
  - `screens()` with no capture returns empty: the panel already falls back to 1920×1080. Zones need a portal session.

The design, decided here:
- **`open()`** only checks, within 2 s (`pollster::block_on` with a timeout), that the portal answers on `org.freedesktop.portal.InputCapture` and supports keyboard and pointer capabilities. It creates no session.
  - Any failure is `unavailable(detail)`. That is the error `t!("this desktop does not let programs share its keyboard and mouse (it needs GNOME 45 or later, or an Xorg session)", "esta área de trabalho não deixa programas compartilharem o teclado e o mouse (precisa do GNOME 45 ou mais novo, ou de uma sessão Xorg)")`, with the detail as context.
  - The driver turns it into the "only receives" notice; plan 3's fallback does this already.
- **`start(sink)` returns at once** after spawning "rdesk-capture". The portal may show a dialog, and the app's window must not hang while it is up.

  The thread runs a current-thread tokio runtime (ashpd's async-io futures run in it) and, in order:
  1. `create_session(None, KEYBOARD | POINTER)`;
  2. `zones` → the running screens;
  3. `set_pointer_barriers(barriers(zones))`;
  4. `connect_to_eis` → `reis::ei::Context` over the fd → `handshake_tokio("rdesk", Receiver)`, binding pointer, button, scroll and keyboard capabilities on each `SeatAdded`;
  5. `enable`.

  Any error before `enable` sends `Local::Unavailable` to the sink, is logged with its detail, and ends the thread.
- **The thread then selects on:**
  - the `Activated`, `Deactivated`, `Disabled` and `ZonesChanged` streams;
  - the ei events;
  - a tokio channel of commands from the trait methods.
- **On `Activated`:**
  - If not crossable, it releases at once.
  - Otherwise it calls the sink with `Edge` from `edge_at(barrier_id, cursor_position)`. On `Pass` (no computer there) it releases at once; on `Swallow` it is away, and it keeps the activation id.
- **While away, ei events go to the sink:**
  - `PointerMotion` through `Carry` → `Motion`;
  - `Button` → `evdev_button`;
  - `ScrollDiscrete` → `ei_scroll_discrete`;
  - `ScrollDelta` → `ei_scroll`, but only in a frame with no discrete scroll;
  - `KeyboardKey` → `keys::from_evdev`;
  - `KeyboardModifiers.locked` → the locks `locks()` returns.

  The compositor already keeps the input from this computer; verdicts are otherwise ignored.
- **`warp(x, y)`** remembers the point. **`grab(false)`** releases the activation with `cursor_position` set to that point and forgets it. **`grab(true)`** does nothing: only an activation takes the input.
- **`crossable(on)`** sets the barriers, or an empty list. Barrier ids are positions in the current list, re-made on `ZonesChanged`.
- **On `Deactivated`** while away, the capture sends `Local::Lost`. **On `Disabled`** (a lock screen, for one), it sends `Local::Lost`, then tries `enable` again every 2 s.
- **`stop()`** sends the stop command: release if away, close the session, join. `ACTIVE` as in `x11.rs`.
- **At home, only a push at an edge is seen.** The compositor shows a program no input outside an activation, so typing or moving here while another computer leads does not take the lead; pushing this computer's pointer into an edge does. This is the spec's Wayland limit, said here so no one looks for the missing touch.
- **`screens()` of the running capture** is the last zones, or `[ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]` before the first zones arrive. The driver's 2 s tick corrects it.

- [ ] **Step 1: Write the failing test** in `wayland.rs`:

```rust
#[test]
fn without_the_portal_it_says_why() {
    let e = format!("{:#}", unavailable("no session bus"));
    assert!(e.contains("GNOME 45"), "{e}");
    assert!(e.contains("no session bus"), "{e}");
}
```

- [ ] **Step 2: Run it to verify it fails.** In Docker: `cargo test -p rdesk-client --lib extend::capture::wayland`.
Expected: compile errors.

- [ ] **Step 3: Implement** `wayland.rs` as described, and route `linux::open` / `linux::screens` to it on Wayland.

- [ ] **Step 4: Run it to verify it passes.** In Docker run:
  - `cargo test -p rdesk-client --lib`;
  - `cargo clippy --workspace --all-targets -- -D warnings`;
  - the Xvfb command of Task 4.

  On Windows, run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test -p rdesk-client --features host`.
Expected: PASS everywhere, clippy clean.

- [ ] **Step 5: Commit** — `git commit -m "Linux on Wayland: the keyboard and mouse taken through the desktop's input capture portal, where it has one"`

---

## Manual verification (after Task 5, on the real computers)

The executor cannot do these. Hand the list to the person with the branch:

1. **Mint (X11) → Windows.** Start the group on Mint with the Windows computer placed at its right, then cross.
   - Expected: the Mint pointer disappears, and typing (Super and Alt+Tab included) reaches Windows.
   - Come back. Expected: the pointer reappears on Mint where it left.
   - Hold Ctrl while crossing, release it on Windows, and come back. Expected: no key acts held on Mint.
2. **Ubuntu 24.04 (Wayland) → Mac.**
   - Starting shows the portal's dialog; allow it. Cross. Expected: the pointer and the keys go to the Mac.
   - Come back. Expected: the pointer is on the Ubuntu screen near the edge it left from.
   - Refuse the dialog. Expected: the notice says this computer only receives.
3. **Ubuntu 22.04 (Wayland)** (or Debian 12 GNOME). Expected: starting says this computer only receives, naming GNOME 45 and the Xorg session.
4. **The lead stays put.** The Mac leads with its pointer on the Ubuntu 24.04 computer and pushes it against Ubuntu's outer edge. Expected: the Mac keeps the lead; Ubuntu does not take it.
5. **Lock screen.** Lock Ubuntu 24.04 while its pointer is away. Expected: the pointer comes home with the notice; after unlocking, crossing works again.

## Execution notes

- **Linux runs in Docker** on this Windows machine. Use the volumes `rdesk-jammy-cargo` (CARGO_HOME, with `/cargo/bin` and `/cargo/rustup`) and `rdesk-jammy-target` (CARGO_TARGET_DIR), and the image `ubuntu:22.04`. Mount the repo read-only at `/src` and run a script from the scratchpad (PowerShell mangles quotes in `sh -c`):

```sh
#!/bin/sh
set -e
export CARGO_HOME=/cargo RUSTUP_HOME=/cargo/rustup CARGO_TARGET_DIR=/target PATH=/cargo/bin:$PATH DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null
apt-get install -y -qq pkg-config libxcb1-dev libxrandr-dev libxdo-dev libdbus-1-dev libpipewire-0.3-dev libwayland-dev libegl-dev libgbm-dev libxkbcommon-dev libgtk-3-dev libasound2-dev cmake clang git curl xz-utils xvfb xauth >/dev/null
mkdir -p /work && cd /src && tar --exclude=./target --exclude=./.git --exclude=./mobile -cf - . | tar -xf - -C /work
cd /work
export PKG_CONFIG_PATH=$(sh .github/scripts/pipewire-headers.sh /tmp/pipewire)
"$@"
```

  Start Docker Desktop if `docker version` fails. Run with `MSYS_NO_PATHCONV=1 docker run --rm -v "<repo>:/src:ro" -v rdesk-jammy-target:/target -v rdesk-jammy-cargo:/cargo -v "<scratchpad>:/scripts:ro" ubuntu:22.04 sh /scripts/linux-test.sh <command>`, redirecting output to a log in the plan's workspace. The first run builds for several minutes: run it in the background.
- **Xvfb has XTEST, XInputExtension 2.x, XFIXES and RANDR,** which is all `x11.rs` uses. It cannot make physical input, so the X11 tests only prove the negatives (injected input, grabs, start and stop). The positive path is the manual check.
- **Python edits** write with `newline='\n'`.
- **If a proto change seems ignored,** run `touch crates/proto/src/*.rs`.
