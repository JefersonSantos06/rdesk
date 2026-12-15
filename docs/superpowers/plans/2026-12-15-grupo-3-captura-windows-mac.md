# Grupo de teclado e mouse, plano 3: a captura no Windows e no Mac — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The keyboard-and-mouse group works for real between Windows and macOS: this computer's physical keyboard and mouse are taken behind the existing `extend::capture::Capture` trait, so "Extend keyboard and mouse…" no longer needs `RDESK_FAKE_CAPTURE=1` on those systems.

**Architecture:** `extend/capture.rs` becomes a module directory. Its pieces:
- `mod.rs`: the trait, the platform choice and the fake;
- `decode.rs`: pure, tested on every system, it turns raw system readings into `Local` input;
- `windows.rs`: low-level hooks on a thread of their own;
- `macos.rs`: a `CGEventTap` on a thread with its own run loop.

The coordinator gains `Local::Lost`, for when the system stops showing this computer's input, and a way to change this computer's screens. The driver passes keys through the Cmd/Ctrl swap the person already chose. The host marks what it injects on the Mac, so the capture never takes it for a touch.

**Tech Stack:** Rust 2024; `windows-sys` 0.61 (more features, no new crate); raw FFI to CoreGraphics, CoreFoundation, ApplicationServices and Carbon on macOS (as `crates/host/src/mac_permissions.rs` does); winit's `PhysicalKeyExtScancode` for key codes on both systems.

**Spec:** `docs/superpowers/specs/2026-12-15-teclado-mouse-compartilhado-design.md` (sections *Restrições por sistema*, *Quem manda*, *Segurança das teclas*, *Riscos*; plans 1 and 2 are on main).

## Global Constraints

- **No input is taken while no group runs:** hooks and taps are installed only in `Capture::start` and removed in `Capture::stop`. `open()`, `available()`, `ready()` and `screens()` install nothing.
- **This computer's own input is never blocked:** a swallowed event is only one the coordinator answered `Swallow`. `stop()` always gives the pointer back (shown, free, hooks gone), even when called while grabbed.
- **Injected input is not a touch:** Windows events with `LLKHF_INJECTED` / `LLMHF_INJECTED` pass untouched and never reach the sink. Mac events whose `kCGEventSourceUserData` equals `rdesk_common::INJECTED_MARK` are treated the same way.
- **Hook and tap callbacks call the sink and return:** no I/O, no blocking channel. Windows removes slow low-level hooks; macOS disables slow taps.
- **Coordinates are the ones the pointer moves in:** physical pixels on Windows, with every coordinate call made under a per-monitor-v2 thread DPI context; points in the global display space on macOS (origin at the main display's top-left, y down).
- **No new crates.** `windows-sys` gains features: `Win32_Graphics_Gdi`, `Win32_UI_HiDpi`, `Win32_System_StationsAndDesktops`.
- **Texts in English and Portuguese** with `t!` / `tf!`, like the rest of the app.
- **Commits:** no `Co-Authored-By` trailer; signed via 1Password (if signing fails, ask the person to unlock it, never bypass).
- **Checks:** `cargo clippy --workspace --all-targets -- -D warnings` stays clean; client UI tests need `--features host`.
- **macOS code is checked by the CI `macos-latest` job.** The machine executing this plan is Windows. Pushing the branch to get that run is a side effect: ask the person before the first push, and push only the plan's branch.

## Review Focus

1. **Pointer already resting on the edge pixel.** Windows may report a pushed pointer already clipped to the screen. Expected: pushing outward from the last pixel still crosses. `decode::edge` treats "on the outermost pixel, moving outward" as an edge, with no history needed (Task 2 tests `an_edge_pixel_moving_out_is_an_edge`).
2. **A pointer pushed between two monitors of the same computer.** Expected: it moves to the other monitor, never crosses to another computer (Task 2 `between_this_computers_monitors_is_no_edge`).
3. **A monitor plugged in or out while the group runs.** Expected: this computer's edges and proportions follow the new screens within a few seconds (Task 1 `this_computers_new_screens_move_its_edges`, Task 3 driver tick).
4. **A Mac password field (Secure Input) or the Windows lock screen while the pointer is away.** Expected: the pointer comes home with a notice and nothing stays pressed (Task 1 `losing_the_capture_brings_the_pointer_home`; detection in Tasks 4 and 5).
5. **The group ending or the app closing while the pointer is away.** Expected: this computer's pointer shows and moves again (Task 4 `stopping_while_grabbed_gives_the_pointer_back`; Task 5 the same in the macOS manual check).

---

## File Structure

- **Move** `crates/client/src/extend/capture.rs` → `crates/client/src/extend/capture/mod.rs`. The trait is unchanged. It holds `available`, `ready`, `screens`, `open`, the fake, and the platform dispatch.
- **Create** `crates/client/src/extend/capture/decode.rs`: pure functions from system readings to `Local`, compiled and tested everywhere.
- **Create** `crates/client/src/extend/capture/windows.rs` (`#[cfg(windows)]`).
- **Create** `crates/client/src/extend/capture/macos.rs` (`#[cfg(target_os = "macos")]`).
- **Modify:**
  - `crates/client/src/extend/coordinator.rs`: `Local::Lost`, `my_screens`.
  - `crates/client/src/extend/driver.rs`: capture as a `Result`, key translation, this computer's screens tick.
  - `crates/client/src/keys.rs`: `from_windows_scan`, `from_mac_keycode`, `for_host`.
  - `crates/client/src/input_only.rs`: its hook uses `keys::from_windows_scan`.
  - `crates/client/src/app/extend.rs`, `app/extend_panel.rs`, `app/mod.rs`: the reason a capture can't start, the swap setting, screens without opening a capture.
  - `crates/common/src/lib.rs`: `INJECTED_MARK`.
  - `crates/host/src/input.rs`: enigo marks its events.
  - `crates/client/Cargo.toml`: `windows-sys` features.

---

### Task 1: The coordinator hears that the capture was lost and that this computer's screens changed

**Files:**
- Modify: `crates/client/src/extend/coordinator.rs`

**Interfaces:**
- Produces:
  - `Local::Lost`: the system stopped showing this computer's input (a Mac password field, the Windows lock screen, a tap the system turned off).
  - `Coordinator::my_screens(&mut self, rects: Vec<ScreenRect>)`.
  - Tasks 3–5 use both.

- [ ] **Step 1: Write the failing tests** in the `tests` module (helpers `coordinator()`, `away()`, `plan()` exist; A is 1920×1080 at (0,0), B 1280×720 at its right):

```rust
#[test]
fn losing_the_capture_brings_the_pointer_home() {
    let mut c = away();
    let (_, outs) = c.local(Local::Lost);
    assert_eq!(outs[..3], [Send(B, InputEvent::ReleaseAll), Warp(1919, 540), Grab(false)]);
    assert!(matches!(outs[3], Notice(_)));
    assert_eq!(c.where_(), Where::Home);
}

#[test]
fn losing_the_capture_at_home_does_nothing() {
    let mut c = Coordinator::new(A, plan(), vec![ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }]);
    c.screens(B, vec![ScreenRect { x: 0, y: 0, w: 1280, h: 720 }]);
    // Not a touch either: no one is told this computer leads.
    assert_eq!(c.local(Local::Lost), (Verdict::Pass, vec![]));
}

#[test]
fn this_computers_new_screens_move_its_edges() {
    let mut c = coordinator();
    c.my_screens(vec![ScreenRect { x: 0, y: 0, w: 2560, h: 1440 }]);
    // Half-way down the new screen is half-way down B (with the old 1080 it would be 480).
    assert_eq!(c.local(Local::Edge { side: Side::Right, x: 2559, y: 720 }).1, vec![Grab(true), Enter(B, 0, 360)]);
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rdesk-client --lib extend::coordinator`
Expected: does not compile: no `Local::Lost`, no `my_screens`.

- [ ] **Step 3: Implement**
  - `Local::Lost` is handled in `local` before the "whoever is touched leads" announcement.
    - At home: `(Pass, [])`.
    - Away at `h`: `(Pass, come_back(h) + [Notice(…)])`.
    - Notice text: "The pointer came back here: this computer stopped showing its keyboard to rdesk (a password field or the lock screen)." / "O cursor voltou para cá: este computador deixou de mostrar o teclado ao rdesk (um campo de senha ou a tela de bloqueio)."
  - `my_screens` replaces the screens `Coordinator::new` was given (the ones `cross` fits into this computer's box). Ignore an empty list.
  - Add `Lost` to every exhaustive `match` on `Local`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p rdesk-client --lib extend::`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/client/src/extend/coordinator.rs
git commit -m "The group's coordinator brings the pointer home when this computer stops showing its input, and follows this computer's screens"
```

---

### Task 2: Reading the system's input, the same on every system

**Files:**
- Move: `crates/client/src/extend/capture.rs` → `crates/client/src/extend/capture/mod.rs` (`git mv`)
- Create: `crates/client/src/extend/capture/decode.rs`
- Modify: `crates/client/src/keys.rs`, `crates/client/src/input_only.rs` (its `hook` module)

**Interfaces:**
- Consumes: `geometry::{ScreenRect, Side}`, `rdesk_proto::{Key, MouseButton}`.
- Produces, in `decode`:
  - `edge(screens: &[ScreenRect], at: (i32, i32), dx: i32, dy: i32) -> Option<(Side, i32, i32)>`;
  - `park_point(screens: &[ScreenRect], at: (i32, i32)) -> (i32, i32)`;
  - `wheel(delta: i16) -> f32`;
  - `mac_modifier_down(keycode: u16, flags: u64) -> Option<bool>`;
  - `mac_button(number: i64) -> Option<MouseButton>`;
  - `mac_scroll(axis1: f64, axis2: f64) -> (f32, f32)`.
- Produces, in `keys`:
  - `#[cfg(windows)] from_windows_scan(scan: u32, extended: bool) -> Option<Key>`;
  - `#[cfg(target_os = "macos")] from_mac_keycode(code: u16) -> Option<Key>`.
- Produces, in `capture`:
  - `available() -> bool`: this system has a capture, or the fake is on. Windows and macOS: true; others: only the fake.
  - `ready() -> Result<()>`: its permissions are given; asks nothing.
  - `screens() -> Vec<ScreenRect>`: this computer's screens, no capture needed.
  - `open() -> Result<Box<dyn Capture>>`: may ask the system for permissions, and says which are missing.

**`edge`, exactly.** `at` is where the system says the pointer now is, clipped or not; `(dx, dy)` is the move.
- **The source screen** is the one holding `(at.0 - dx, at.1 - dy)`. If none holds it, the one holding `at`. If none holds that either, the nearest to `at`.
- **When `at` lies in some screen:**
  - Check each axis the pointer moves along: left when `dx < 0`, right when `dx > 0`, top when `dy < 0`, bottom when `dy > 0`.
  - It is an edge of that side when `at` is on that side's last pixel of its screen and the pixel one step beyond is in no screen.
- **When `at` lies in no screen:** the edge is the side of the source screen it went past.
- **Corners:** if two sides qualify, take the axis with the larger `|d|`; on a tie, horizontal.
- **The point returned** is `at` clamped into the source screen.

- [ ] **Step 1: Write the failing tests** in `decode.rs` (`#[cfg(test)] mod tests`):

```rust
const ONE: [ScreenRect; 1] = [ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];

#[test]
fn an_edge_pixel_moving_out_is_an_edge() {
    assert_eq!(edge(&ONE, (0, 500), -3, 0), Some((Side::Left, 0, 500)));
    assert_eq!(edge(&ONE, (1919, 10), 2, 0), Some((Side::Right, 1919, 10)));
    assert_eq!(edge(&ONE, (700, 1079), 0, 5), Some((Side::Bottom, 700, 1079)));
}

#[test]
fn moving_along_an_edge_is_no_edge() {
    assert_eq!(edge(&ONE, (0, 500), 0, 4), None);
    assert_eq!(edge(&ONE, (0, 500), 3, 0), None);
    assert_eq!(edge(&ONE, (5, 500), -3, 0), None);
}

#[test]
fn past_the_screen_is_an_edge() {
    assert_eq!(edge(&ONE, (-7, 500), -7, 0), Some((Side::Left, 0, 500)));
    assert_eq!(edge(&ONE, (900, -2), 1, -9), Some((Side::Top, 900, 0)));
}

#[test]
fn between_this_computers_monitors_is_no_edge() {
    let two = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
    assert_eq!(edge(&two, (0, 500), -3, 0), None);
    assert_eq!(edge(&two, (-1920, 500), -3, 0), Some((Side::Left, -1920, 500)));
}

#[test]
fn a_gap_beside_a_smaller_monitor_is_an_edge() {
    let ragged = [ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 1920, y: 0, w: 1280, h: 720 }];
    assert_eq!(edge(&ragged, (1919, 900), 4, 0), Some((Side::Right, 1919, 900)));
    assert_eq!(edge(&ragged, (1919, 300), 4, 0), None);
}

#[test]
fn a_corner_goes_by_the_bigger_move() {
    assert_eq!(edge(&ONE, (0, 0), -2, -5), Some((Side::Top, 0, 0)));
    assert_eq!(edge(&ONE, (0, 0), -3, -3), Some((Side::Left, 0, 0)));
}

#[test]
fn the_pointer_parks_in_the_middle_of_its_screen() {
    let two = [ScreenRect { x: -1920, y: 0, w: 1920, h: 1080 }, ScreenRect { x: 0, y: 0, w: 1920, h: 1080 }];
    assert_eq!(park_point(&two, (-1920, 10)), (-960, 540));
    assert_eq!(park_point(&two, (5000, 10)), (960, 540));
}

#[test]
fn wheels_and_buttons() {
    assert_eq!(wheel(120), 1.0);
    assert_eq!(wheel(-60), -0.5);
    assert_eq!(mac_button(0), Some(MouseButton::Left));
    assert_eq!(mac_button(2), Some(MouseButton::Middle));
    assert_eq!(mac_button(4), Some(MouseButton::Forward));
    assert_eq!(mac_button(9), None);
    // Positive Axis1: up; positive Axis2: left (the protocol's dx is positive to the right).
    assert_eq!(mac_scroll(1.5, 2.0), (-2.0, 1.5));
}

#[test]
fn mac_modifiers_by_side() {
    const SHIFT: u64 = 0x2_0000;
    assert_eq!(mac_modifier_down(0x38, SHIFT | 0x2), Some(true), "left Shift down");
    assert_eq!(mac_modifier_down(0x38, SHIFT | 0x4), Some(false), "left let go, right still held");
    assert_eq!(mac_modifier_down(0x36, 0x10_0000 | 0x10), Some(true), "right Cmd");
    assert_eq!(mac_modifier_down(0x3E, 0), Some(false), "right Control up");
    assert_eq!(mac_modifier_down(0x39, 0x1_0000), None, "Caps Lock is a press, not a hold");
}
```

In `keys.rs` tests:

```rust
#[cfg(windows)]
#[test]
fn windows_scan_codes() {
    assert_eq!(from_windows_scan(0x1E, false), Some(Key::KeyA));
    assert_eq!(from_windows_scan(0x4B, true), Some(Key::ArrowLeft));
    assert_eq!(from_windows_scan(0x5B, true), Some(Key::MetaLeft));
    assert_eq!(from_windows_scan(0x1D, true), Some(Key::ControlRight));
}

#[cfg(target_os = "macos")]
#[test]
fn mac_key_codes() {
    assert_eq!(from_mac_keycode(0x00), Some(Key::KeyA));
    assert_eq!(from_mac_keycode(0x37), Some(Key::MetaLeft));
    assert_eq!(from_mac_keycode(0x3A), Some(Key::AltLeft));
    assert_eq!(from_mac_keycode(0x3B), Some(Key::ControlLeft));
    assert_eq!(from_mac_keycode(0x7B), Some(Key::ArrowLeft));
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rdesk-client --lib extend::capture::decode keys::`
Expected: does not compile: `decode`, `from_windows_scan` missing.

- [ ] **Step 3: Implement.**
  - `decode` follows the rules above. `park_point` returns the centre of the screen holding `at`, or of the nearest screen. `wheel` is `delta / 120`.
  - `mac_modifier_down` reads the device-dependent bits:
    - Ctrl: left `0x1`, right `0x2000`;
    - Shift: left `0x2`, right `0x4`;
    - Cmd: left `0x8`, right `0x10`;
    - Opt: left `0x20`, right `0x40`.
  - Keycodes: Shift `0x38` (left) / `0x3C` (right); Control `0x3B` / `0x3E`; Option `0x3A` / `0x3D`; Cmd `0x37` / `0x36`.
  - Every other keycode gives `None`.
  - `from_windows_scan` and `from_mac_keycode` go through `PhysicalKey::from_scancode` (Windows: `scan | 0xE000` when extended) and `keys::map`.
  - Move the existing hook in `input_only.rs` onto `from_windows_scan`. Its behaviour is unchanged.
  - In `capture/mod.rs`:
    - `available()`: `cfg!(any(windows, target_os = "macos"))` or the fake env var.
    - `ready()` and `screens()` call the platform module. Until Tasks 4–5, those modules are stubs: `ready()` returns `Err` with the existing "not available on this system yet" text, and `screens()` returns the 1920×1080 placeholder.
    - `open()` keeps the fake first.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p rdesk-client --lib`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add -A crates/client/src/extend crates/client/src/keys.rs crates/client/src/input_only.rs
git commit -m "Reading the system's input the same way everywhere: where the pointer leaves the screens, wheels, buttons and Mac modifiers"
```

---

### Task 3: The driver uses the person's key swap, follows this computer's screens and says why it only receives

**Files:**
- Modify: `crates/client/src/extend/driver.rs`, `crates/client/src/keys.rs`, `crates/client/tests/extend.rs`, `crates/client/src/app/extend.rs` (the `Setup` it builds)

**Interfaces:**
- Consumes: `Coordinator::my_screens` (Task 1), `keys::swap_cmd_ctrl`.
- Produces:
  - `keys::for_host(key: Key, this_os: &str, host_os: &str, swap: bool) -> Key`: `swap_cmd_ctrl(key)` when `swap && this_os == "macos" && host_os != "macos"`, else `key`.
  - `Setup.capture: std::result::Result<Arc<dyn Capture>, String>`: the error is the reason this computer only receives.
  - `Setup.swap_cmd_ctrl: bool`.
  - `const SCREENS_EVERY: Duration = Duration::from_secs(2)` in the driver.
  - `Fake::set_screens(&self, screens: Vec<ScreenRect>)`: the fake's screens become a `Mutex`.

- [ ] **Step 1: Write the failing tests**

In `keys.rs`:

```rust
#[test]
fn keys_cross_as_the_person_chose() {
    assert_eq!(for_host(Key::MetaLeft, "macos", "windows", true), Key::ControlLeft);
    assert_eq!(for_host(Key::MetaLeft, "macos", "windows", false), Key::MetaLeft);
    assert_eq!(for_host(Key::MetaLeft, "macos", "macos", true), Key::MetaLeft, "Mac to Mac stays");
    assert_eq!(for_host(Key::ControlLeft, "windows", "macos", true), Key::ControlLeft, "only a Mac keyboard swaps");
}
```

In `tests/extend.rs`, a phase after the crossing phases: `this_computers_new_screens_reach_the_group`.
- Call `fake.set_screens(...)` with a screen twice as tall.
- Wait 2.5 s.
- Push `Local::Edge` at its right edge, half-way down.
- Assert that the pointer enters host B half-way down its screen, observed the way the earlier phases observe it.
- Then bring it back as they do.

Change the receive-only phase to pass `Err("test".into())`.

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rdesk-client --lib keys:: ; cargo test -p rdesk-client --test extend`
Expected: does not compile (`for_host`, `set_screens`, `Err(..)` for `capture`).

- [ ] **Step 3: Implement**
  - The driver remembers each member's `HostInfo.os` from `UiEvent::Connected(info)`. Every `InputEvent::Key` it sends goes through `for_host(key, std::env::consts::OS, os, swap)`. Before the host's OS is known, it uses `""` for it (that counts as not a Mac).
  - A `tokio::time::interval(SCREENS_EVERY)` in `run` compares `capture.screens()` with the last list. On a change it calls `coord.my_screens`.
  - The receive-only notice gains the reason: "This computer only receives in the keyboard-and-mouse group: {why}" / "Este computador só recebe no grupo de teclado e mouse: {why}".
  - `app/extend.rs` builds `capture: capture::open().map(Arc::from).map_err(|e| format!("{e:#}"))` and `swap_cmd_ctrl` from a new `Here.swap_cmd_ctrl: bool`. Task 6 fills that field from the app's config; until then `app/mod.rs` passes `false`.

- [ ] **Step 4: Run the tests and see them pass**

Run: `cargo test -p rdesk-client --lib ; cargo test -p rdesk-client --test extend ; cargo test -p rdesk-client --features host --lib app::extend`
Expected: all pass.

- [ ] **Step 5: Commit**

```bash
git add crates/client
git commit -m "The group sends keys the way the person chose, follows this computer's screens and says why it only receives"
```

---

### Task 4: The capture on Windows

**Files:**
- Create: `crates/client/src/extend/capture/windows.rs`
- Modify: `crates/client/src/extend/capture/mod.rs` (dispatch), `crates/client/Cargo.toml` (features `Win32_Graphics_Gdi`, `Win32_UI_HiDpi`, `Win32_System_StationsAndDesktops`)

**Interfaces:**
- Consumes: `decode::{edge, park_point, wheel}`, `keys::{from_windows_scan, locks}`, `Local` including `Lost`.
- Produces:
  - `windows::Win` implementing `Capture`;
  - `windows::screens() -> Vec<ScreenRect>`;
  - `windows::ready() -> Result<()>` (always `Ok`);
  - `capture::open()` on Windows returns `Box::new(Win::new())`.

**How it works (the decisions):**
- **One capture at a time.** Its state lives in `static STATE: Mutex<Option<State>>`, as `input_only::hook` keeps its sink. `start` while one runs is an error.
- **`start` spawns the thread "rdesk-capture".** The thread:
  - sets `SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)`;
  - installs `WH_KEYBOARD_LL` and `WH_MOUSE_LL`;
  - creates the hider window and a 500 ms thread timer;
  - runs `GetMessageW`;
  - reports install success or failure back to `start` before `start` returns.
- **`stop`** posts `WM_QUIT` to that thread and joins it. The thread unhooks, hides and destroys the hider window, and clears the state.
- **Mouse procedure** (injected events pass untouched):
  - **Not grabbed:** `(dx, dy) = pt - last`, then `last = pt`. Send `Local::Motion`. If `decode::edge(screens, pt, dx, dy)` gives one, also send `Local::Edge`. The event is swallowed when the last verdict is `Swallow`.
  - **Grabbed:** `(dx, dy) = pt - park`. A zero move passes. Otherwise send `Motion`, and swallow on `Swallow`.
  - **Buttons:** `WM_[LRM]BUTTON{DOWN,UP}`. `WM_XBUTTON*` maps `XBUTTON1` → `Back` and `XBUTTON2` → `Forward`.
  - **Wheels:** `WM_MOUSEWHEEL` → `Scroll { dx: 0, dy: wheel(hi) }`; `WM_MOUSEHWHEEL` → `Scroll { dx: wheel(hi), dy: 0 }`.
- **Keyboard procedure** (injected keys pass untouched): `WM_KEYDOWN` / `WM_SYSKEYDOWN` are down, the `UP` pair are up. `from_windows_scan(scanCode, LLKHF_EXTENDED)` gives the key; an unknown key passes.
- **`grab(true)`** posts a message to the capture thread. There, it parks the pointer: `park = park_point(screens, GetCursorPos)`, then `SetCursorPos(park)`, then shows the hider window centred on `park` with `SW_SHOWNOACTIVATE`. **`grab(false)`** hides the window, ends the park, and sets `last = GetCursorPos`.
- **`warp(x, y)`** calls `SetCursorPos` under the per-monitor-v2 context and sets `last`.
- **The hider window** hides the pointer without taking focus:
  - a 64×64 `WS_POPUP`;
  - extended styles `WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED`, with alpha 1;
  - a class with no cursor;
  - it answers `WM_SETCURSOR` with `SetCursor(null)` and `WM_MOUSEACTIVATE` with `MA_NOACTIVATE`.

  If the pointer still shows, the group works anyway: ledger a ruling.
- **The 500 ms timer** opens the input desktop (`OpenInputDesktop` + `GetUserObjectInformationW(UOI_NAME)`). When its name stops being `Default` (the lock screen, a UAC prompt), it sends `Local::Lost` once, then not again until it is back.
- **`screens()`** uses `EnumDisplayMonitors` + `GetMonitorInfoW` (`rcMonitor`), under the per-monitor-v2 context.
- **`locks()`** comes from `keys::locks()`; Num Lock off when unknown.

- [ ] **Step 1: Write the failing tests** (`#[cfg(test)]` in `windows.rs`; they install real hooks only for a moment and send no input):

```rust
#[test]
fn screens_are_the_monitors() {
    let s = screens();
    assert!(!s.is_empty());
    assert!(s.iter().any(|r| r.x == 0 && r.y == 0), "the primary monitor is at 0,0");
}

#[test]
fn one_capture_at_a_time_and_stopping_frees_it() {
    let a = Win::new();
    a.start(Box::new(|_| Verdict::Pass)).unwrap();
    assert!(Win::new().start(Box::new(|_| Verdict::Pass)).is_err());
    a.stop();
    let b = Win::new();
    b.start(Box::new(|_| Verdict::Pass)).unwrap();
    b.stop();
}

#[test]
fn stopping_while_grabbed_gives_the_pointer_back() {
    let c = Win::new();
    c.start(Box::new(|_| Verdict::Pass)).unwrap();
    c.grab(true);
    c.stop();
    // Hooks gone and the hider window destroyed: a new capture starts and the state is empty.
    assert!(STATE.lock().unwrap().is_none());
}
```

- [ ] **Step 2: Run them and watch them fail**

Run: `cargo test -p rdesk-client --lib extend::capture::windows`
Expected: does not compile (`Win`, `screens` missing).

- [ ] **Step 3: Implement** as described above. Wire `open`, `ready` and `screens` in `mod.rs` to `windows::*` under `#[cfg(windows)]`.

- [ ] **Step 4: Run the tests, the whole client and clippy**

Run: `cargo test -p rdesk-client --lib ; cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass; no warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/client
git commit -m "Windows: this computer's keyboard and mouse taken for the group by low-level hooks, the pointer parked and hidden while away"
```

---

### Task 5: The capture on macOS, and the host marking what it types

**Files:**
- Create: `crates/client/src/extend/capture/macos.rs`
- Modify:
  - `crates/client/src/extend/capture/mod.rs` (dispatch);
  - `crates/common/src/lib.rs` (`pub const INJECTED_MARK: i64 = 0x7264_6573;`, "rdes");
  - `crates/host/src/input.rs` (enigo settings).

**Interfaces:**
- Consumes: `decode::{edge, mac_modifier_down, mac_button, mac_scroll}`, `keys::{from_mac_keycode, locks}`, `Local::Lost`.
- Produces:
  - `macos::Mac` implementing `Capture`;
  - `macos::screens()`;
  - `macos::ready() -> Result<()>`: `CGPreflightListenEventAccess() && AXIsProcessTrusted()`, asking nothing;
  - `macos::open()`: if not ready, asks the system once per process (`CGRequestListenEventAccess`, and `AXIsProcessTrustedWithOptions` with the prompt) and returns the permission text. Otherwise it returns `Mac`.
  - In the host, `fn enigo_settings() -> enigo::Settings` with `event_source_user_data: Some(rdesk_common::INJECTED_MARK)`.

**Permission text:** "To share this Mac's keyboard and mouse, allow rdesk in System Settings → Privacy & Security → Accessibility and Input Monitoring, then start again." / "Para compartilhar o teclado e o mouse deste Mac, permita o rdesk em Ajustes do Sistema → Privacidade e Segurança → Acessibilidade e Monitoramento de Entrada, e comece de novo."

**How it works (the decisions):**
- **One capture at a time,** with its state in a `static Mutex<Option<State>>`.
- **`start` spawns a thread.** The thread:
  - creates the tap: `CGEventTapCreate(kCGHIDEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault, mask, callback, null)`;
  - adds its run-loop source with `kCFRunLoopCommonModes`;
  - enables it and keeps its `CFRunLoopGetCurrent()` in the state;
  - reports success, or the permission text when the tap is null;
  - runs `CFRunLoopRun()`.
- **`stop`:**
  - calls `CFRunLoopStop` on that loop and joins the thread;
  - if grabbed, re-associates the pointer and shows the cursor;
  - releases the tap and the source.
- **The mask** covers mouse moved, the three dragged types, left/right/other down and up, key down and up, flags changed and scroll wheel.
- **The callback:**
  - **Disabled tap:** `kCGEventTapDisabledByTimeout` / `ByUserInput` re-enables the tap and sends `Local::Lost`.
  - **Injected events:** an event whose `kCGEventSourceUserData` (field 42) equals `INJECTED_MARK` is returned untouched.
  - **Moves:** `(dx, dy)` comes from fields 4/5 (`kCGMouseEventDeltaX/Y`). Send `Motion`.
    - Not grabbed: also check `decode::edge(screens, location, dx, dy)` for an `Edge`.
    - Grabbed: the location is frozen, so only the deltas count.
  - **Buttons:** `mac_button(field 3)`.
  - **Keys:** `from_mac_keycode(field 9)` gives the key. Auto-repeat is still a down.
  - **Flags changed:**
    - a modifier goes through `mac_modifier_down(keycode, CGEventGetFlags)`;
    - Caps Lock (`0x39`) sends `Key CapsLock` down, then up;
    - other keycodes (Fn) pass.
  - **Scroll:** `mac_scroll(CGEventGetDoubleValueField(ev, 93), …94)`.
  - **Verdict:** `Swallow` returns null.
- **The Secure Input watchdog** is a second thread. Every 500 ms it checks `IsSecureEventInputEnabled()` (Carbon). On the change to on, it sends `Local::Lost` once.
- **`grab(true)`:**
  - `CGAssociateMouseAndMouseCursorPosition(0)`;
  - once per process, the private property that lets a background app hide the cursor: `CGSSetConnectionProperty(_CGSDefaultConnection(), _CGSDefaultConnection(), "SetsCursorInBackground", kCFBooleanTrue)`;
  - `CGDisplayHideCursor(0)`.
- **`grab(false)`:** associate `1`, then `CGDisplayShowCursor(0)`.
- **`warp`:** `CGWarpMouseCursorPosition` then `CGAssociateMouseAndMouseCursorPosition(1)` when not grabbed. Create a source with its suppression interval set to 0 (`CGEventSourceSetLocalEventsSuppressionInterval`) once, so the pointer moves at once after a warp.
- **`screens()`:** `CGGetActiveDisplayList` + `CGDisplayBounds`, in points.
- **`locks()`:** caps from `keys::locks()`; Num Lock `false`.

- [ ] **Step 1: Write the failing tests**

In `macos.rs` (`#[cfg(test)]`; these run on the CI macOS job):

```rust
#[test]
fn screens_are_the_displays() {
    let s = screens();
    assert!(!s.is_empty());
    assert!(s.iter().any(|r| r.x == 0 && r.y == 0), "the main display is at 0,0");
}

#[test]
fn without_permission_it_says_which() {
    if let Err(e) = ready() {
        let e = format!("{e:#}");
        assert!(e.contains("Input Monitoring") || e.contains("Monitoramento de Entrada"), "{e}");
    }
}
```

In `crates/host/src/input.rs` (`#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]`):

```rust
#[test]
fn what_the_host_types_is_marked_as_rdesks() {
    assert_eq!(enigo_settings().event_source_user_data, Some(rdesk_common::INJECTED_MARK));
}
```

- [ ] **Step 2: Watch them fail where they can run**
  - Run on this machine: `cargo test -p rdesk-host --lib` and `cargo test -p rdesk-client --lib`. Expected: still green here; the new tests are not compiled on Windows.
  - Linux (Docker, per the dev notes: `rdesk-jammy-*` volumes): `cargo test -p rdesk-host --lib what_the_host_types`. Expected: does not compile, `enigo_settings` missing.

- [ ] **Step 3: Implement** as described. Raw FFI with `#[link(name = "CoreGraphics" | "CoreFoundation" | "ApplicationServices" | "Carbon", kind = "framework")]`, as in `mac_permissions.rs`. The host's `Enigo::new` takes `enigo_settings()`.

- [ ] **Step 4: Run it everywhere it runs**
  - Windows: `cargo test --workspace ; cargo clippy --workspace --all-targets -- -D warnings`.
  - Linux (Docker): `cargo test -p rdesk-host --lib what_the_host_types`.
  - macOS: ask the person, then push the branch. Read the `CI` run's `macos-latest` job (`gh run watch`).

  Expected: all green. On macOS, `screens_are_the_displays` passes, and `without_permission_it_says_which` passes. CI has no permissions, so there it checks the text.

- [ ] **Step 5: Commit** (before the push of Step 4)

```bash
git add crates/client crates/common crates/host
git commit -m "macOS: this Mac's keyboard and mouse taken for the group by an event tap, asking for its permissions; the host marks what it types"
```

---

### Task 6: The app says what is missing before the group starts

**Files:**
- Modify:
  - `crates/client/src/app/mod.rs` (`open_extend`, `Here`);
  - `crates/client/src/app/extend_panel.rs` (a line under the canvas, `gallery()`);
  - `crates/client/src/app/gallery.rs` (registration, if needed).

**Interfaces:**
- Consumes: `capture::{ready, screens, open}` (Tasks 2, 4, 5), `Here.swap_cmd_ctrl` (Task 3).
- Produces: `Panel::open(me, size, saved, may_join, missing: Option<String>)`. When `missing` is `Some`, the panel shows it under the canvas with an "Allow…" / "Permitir…" button, which calls `capture::open()` (the system shows its own dialogs). Starting is still allowed: this computer then only receives.

- [ ] **Step 1: Write the failing test.** Add a gallery screen `extend-permission`: the panel opened with `missing: Some(<the Mac text>)`. Add it to the snapshot test as the other screens are.

- [ ] **Step 2: Run it and watch it fail**

Run: `cargo test -p rdesk-client --features host --lib gallery`
Expected: does not compile (`Panel::open` takes 4 arguments).

- [ ] **Step 3: Implement**
  - `open_extend` takes the panel size from `capture::screens()` (bounding box), no longer from `open()`.
  - It passes `capture::ready().err().map(|e| format!("{e:#}"))`.
  - `Here.swap_cmd_ctrl` comes from the app's client config (`swap_cmd_ctrl`, the setting the viewer uses).

- [ ] **Step 4: Run the tests and look at the screen**

Run: `cargo test -p rdesk-client --features host ; $env:RDESK_GALLERY='extend'; cargo test -p rdesk-client --features host --lib gallery`
Expected:
- all pass;
- the `extend-permission` PNG shows the text and the button, readable, under the canvas;
- look at it.

- [ ] **Step 5: Commit**

```bash
git add crates/client
git commit -m "The arrangement panel says which permissions a Mac still needs before the group starts"
```

---

## Manual verification (after Task 6, on the real computers)

The executor cannot do these; hand the list to the person with the branch:

1. **Windows → Mac:**
   - Start the group on the Windows app with the Mac placed at its right.
   - Push the pointer through the right edge. Expected: it appears on the Mac's left edge at the same proportional height; the Windows pointer disappears; typing goes to the Mac.
   - Come back. Expected: the Windows pointer reappears where it left, in the same app.
2. **Mac → Windows:**
   - Start from the Mac (first time: the permission text, the system dialogs, start again).
   - Cross. Expected: Cmd+C on the Mac copies on Windows when "swap Cmd and Ctrl" is on; the Windows key and Alt+Tab reach Windows.
3. **Getting control back:**
   - **Mac:** Ctrl+Option+Esc while away brings the pointer home. A password field focused on the Mac while away from it brings the pointer home with the notice.
   - **Windows:** Win+L while away. Expected: the pointer comes home with the notice and nothing stays pressed.
4. **Scrolling:** a wheel up while away scrolls up there. Expected: both directions match the local ones, horizontal included.
5. **Quitting while away:** quit the app from the tray while away. Expected: the pointer shows and moves here.

## Execution notes

- Tasks 1–3 run and test entirely on this Windows machine.
- Task 4 needs a Windows desktop session. The tests install hooks only for a moment and send no input.
- Task 5's macOS code is only compiled and tested by CI, or on the person's Mac. Get the person's go-ahead before the first push.
