//! Windows: embed `windows/rdesk.exe.manifest`, which keeps the console window away when the
//! app starts at login or from the Start menu (the program stays a console program, so the
//! command line works as before).

fn main() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("windows/rdesk.exe.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" && env == "msvc" {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    }
}
