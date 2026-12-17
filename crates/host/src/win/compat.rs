//! What newer Windows has and Windows 7 lacks, looked up when the program runs: a function
//! imported by name that Windows does not have keeps the whole program from starting.

use windows_sys::Win32::Foundation::HWND;

/// `name` from `dll` (already loaded, or loaded now), if this Windows has it.
fn function(dll: &std::ffi::CStr, name: &std::ffi::CStr) -> Option<unsafe extern "system" fn() -> isize> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    unsafe {
        let lib = LoadLibraryA(dll.as_ptr().cast());
        if lib.is_null() {
            return None;
        }
        GetProcAddress(lib, name.as_ptr().cast())
    }
}

/// Tell Windows this program handles scaled displays itself, or it virtualizes coordinates
/// and capture sizes: per monitor on Windows 10 1703 and newer, for the whole system before.
pub fn set_dpi_aware() {
    use windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
    type PerMonitor = unsafe extern "system" fn(isize) -> i32;
    if let Some(f) = function(c"user32.dll", c"SetProcessDpiAwarenessContext") {
        let f: PerMonitor = unsafe { std::mem::transmute(f) };
        if unsafe { f(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 as isize) } != 0 {
            return;
        }
    }
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::SetProcessDPIAware() };
}

/// The DPI `hwnd` is shown at: its monitor's on Windows 10 1607 and newer, the system's before.
///
/// # Safety
/// `hwnd` is a window of this process.
pub unsafe fn dpi_for_window(hwnd: HWND) -> u32 {
    use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, LOGPIXELSX, ReleaseDC};
    type ForWindow = unsafe extern "system" fn(HWND) -> u32;
    if let Some(f) = function(c"user32.dll", c"GetDpiForWindow") {
        let f: ForWindow = unsafe { std::mem::transmute(f) };
        let dpi = unsafe { f(hwnd) };
        if dpi != 0 {
            return dpi;
        }
    }
    unsafe {
        let dc = GetDC(std::ptr::null_mut());
        let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32);
        ReleaseDC(std::ptr::null_mut(), dc);
        if dpi > 0 { dpi as u32 } else { 96 }
    }
}
