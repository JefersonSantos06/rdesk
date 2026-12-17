//! The build for Windows 7 (`x86_64-win7-windows-msvc`, see `.cargo/config.toml`): DLLs that
//! Windows 7 lacks, or whose functions it lacks, are loaded only when first used
//! (`/DELAYLOAD`), and this hook stands in when they are missing.
//!
//! - `combase.dll` (Windows 8 and newer): the `windows` crate imports COM's memory and
//!   marshaling functions from it; on Windows 7 the same functions are in `ole32.dll`.
//! - `mmdevapi.dll`'s `ActivateAudioInterfaceAsync` (Windows 8 and newer): cpal opens the
//!   default speakers with it, which the host's Windows 7 build never does; if something
//!   still calls it, it fails with `E_NOTIMPL` instead of ending the program.

use std::ffi::{CStr, c_char, c_void};

/// `DelayLoadInfo` from `delayimp.h`.
#[repr(C)]
struct DelayLoadInfo {
    cb: u32,
    pidd: *const c_void,
    ppfn: *mut *const c_void,
    dll: *const c_char,
    by_name: i32,
    /// The function's name when `by_name`, else its ordinal.
    name: *const c_char,
    module: *mut c_void,
    found: *const c_void,
    last_error: u32,
}

const DLI_FAIL_LOAD_LIB: u32 = 3;
const DLI_FAIL_GET_PROC: u32 = 4;
const E_NOTIMPL: i32 = 0x8000_4001_u32 as i32;

type Hook = unsafe extern "system" fn(u32, *const DelayLoadInfo) -> *const c_void;

/// Called by the delay-load helper when a DLL or a function is missing.
#[unsafe(no_mangle)]
#[allow(non_upper_case_globals)]
static __pfnDliFailureHook2: Hook = failure;

unsafe extern "system" fn failure(note: u32, info: *const DelayLoadInfo) -> *const c_void {
    let info = unsafe { &*info };
    let dll = unsafe { CStr::from_ptr(info.dll) }.to_bytes();
    match note {
        DLI_FAIL_LOAD_LIB if dll.eq_ignore_ascii_case(b"combase.dll") => {
            use windows_sys::Win32::System::LibraryLoader::LoadLibraryA;
            unsafe { LoadLibraryA(c"ole32.dll".as_ptr().cast()) as *const c_void }
        }
        DLI_FAIL_GET_PROC
            if info.by_name != 0
                && dll.eq_ignore_ascii_case(b"mmdevapi.dll")
                && unsafe { CStr::from_ptr(info.name) }.to_bytes() == b"ActivateAudioInterfaceAsync" =>
        {
            activate_audio_interface_async as *const c_void
        }
        _ => std::ptr::null(),
    }
}

unsafe extern "system" fn activate_audio_interface_async(
    _path: *const u16,
    _iid: *const c_void,
    _params: *const c_void,
    _handler: *mut c_void,
    _operation: *mut *mut c_void,
) -> i32 {
    E_NOTIMPL
}
