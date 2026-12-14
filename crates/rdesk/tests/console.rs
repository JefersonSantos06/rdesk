//! Windows: rdesk.exe carries the manifest (build.rs) that keeps a console window from opening
//! when the app starts at login or from the Start menu.

#[cfg(all(windows, target_env = "msvc"))]
#[test]
fn the_program_opens_no_console_window_of_its_own() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_rdesk")).unwrap();
    let has = |s: &str| exe.windows(s.len()).any(|w| w == s.as_bytes());
    assert!(has("consoleAllocationPolicy"), "no consoleAllocationPolicy in the manifest");
    assert!(has(">detached<"), "consoleAllocationPolicy is not detached");
}
