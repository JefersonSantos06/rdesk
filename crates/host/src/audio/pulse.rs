//! PulseAudio's simple API (`pa_simple_*`), loaded from `libpulse-simple.so.0` when first used
//! rather than linked: a computer without PulseAudio (a server reached only by terminal, files
//! and tunnels) still starts the host and updates it with `dpkg -i`, which installs no new
//! dependencies; it just sends no sound. The declarations follow `pulse/simple.h`,
//! `pulse/sample.h`, `pulse/def.h` and `pulse/error.h`.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::OnceLock;

use anyhow::{Result, anyhow};

/// The library, which brings `libpulse.so.0` (where `pa_strerror` lives) with it.
const LIBRARY: &str = "libpulse-simple.so.0";

/// `PA_SAMPLE_FLOAT32LE` of `enum pa_sample_format` (U8, ALAW, ULAW, S16LE, S16BE, FLOAT32LE).
const PA_SAMPLE_FLOAT32LE: c_int = 5;
/// `PA_STREAM_RECORD` of `enum pa_stream_direction` (NODIRECTION, PLAYBACK, RECORD).
const PA_STREAM_RECORD: c_int = 2;

/// `pa_sample_spec`.
#[repr(C)]
struct SampleSpec {
    /// A `pa_sample_format_t` (a C enum).
    format: c_int,
    rate: u32,
    channels: u8,
}

/// `pa_buffer_attr`; `u32::MAX` (`(uint32_t) -1`) leaves a field to the server.
#[repr(C)]
struct BufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

/// The opaque `pa_simple`.
#[repr(C)]
struct PaSimple {
    _private: [u8; 0],
}

/// `pa_simple_new(server, name, dir, dev, stream_name, ss, map, attr, error)`; `map` is a
/// `const pa_channel_map *`, always null here (the default map for the channels).
type NewFn = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const SampleSpec,
    *const c_void,
    *const BufferAttr,
    *mut c_int,
) -> *mut PaSimple;
/// `pa_simple_read(s, data, bytes, error)`: 0, or a negative number with `error` set.
type ReadFn = unsafe extern "C" fn(*mut PaSimple, *mut c_void, usize, *mut c_int) -> c_int;
/// `pa_simple_free(s)`.
type FreeFn = unsafe extern "C" fn(*mut PaSimple);
/// `pa_strerror(error)`: a static string.
type StrErrorFn = unsafe extern "C" fn(c_int) -> *const c_char;

struct Api {
    new: NewFn,
    read: ReadFn,
    free: FreeFn,
    strerror: StrErrorFn,
    /// Kept loaded for as long as the program runs (the functions above point into it).
    _library: libloading::Library,
}

impl Api {
    fn load(name: &str) -> Result<Self, String> {
        // SAFETY: loading the PulseAudio client library runs its initialisers, which have no
        // requirements on the caller; nothing else in the program depends on it being absent.
        let library = unsafe { libloading::Library::new(name) }.map_err(|e| e.to_string())?;
        // SAFETY: each type is the C signature of the symbol of the same name in the PulseAudio
        // headers (see the type aliases); the pointers are copied out while `library` lives,
        // and `library` is kept in the same struct, so they never outlive it.
        unsafe {
            let new = *library.get::<NewFn>(b"pa_simple_new\0").map_err(|e| e.to_string())?;
            let read = *library.get::<ReadFn>(b"pa_simple_read\0").map_err(|e| e.to_string())?;
            let free = *library.get::<FreeFn>(b"pa_simple_free\0").map_err(|e| e.to_string())?;
            let strerror = *library.get::<StrErrorFn>(b"pa_strerror\0").map_err(|e| e.to_string())?;
            Ok(Self { new, read, free, strerror, _library: library })
        }
    }

    fn error(&self, code: c_int) -> String {
        // SAFETY: pa_strerror takes any number and returns null or a static C string.
        let s = unsafe { (self.strerror)(code) };
        if s.is_null() {
            return format!("PulseAudio error {code}");
        }
        // SAFETY: not null, so a NUL-terminated string that lives for the whole program.
        unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned()
    }
}

/// The library, loaded once (`Err`: why it could not be).
fn api() -> Result<&'static Api, &'static str> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| Api::load(LIBRARY).inspect_err(|e| tracing::debug!("no PulseAudio client library: {e}")))
        .as_ref()
        .map_err(String::as_str)
}

/// Whether the PulseAudio client library is on this computer.
pub fn available() -> bool {
    api().is_ok()
}

/// A recording stream of 32-bit float little-endian samples.
pub struct Record {
    api: &'static Api,
    stream: *mut PaSimple,
}

impl Record {
    /// Record `device` (such as `@DEFAULT_MONITOR@`) at `rate` Hz with `channels` channels,
    /// handed over `fragsize` bytes at a time.
    pub fn new(app: &str, device: &str, stream: &str, rate: u32, channels: u8, fragsize: u32) -> Result<Self> {
        let api = api().map_err(|e| anyhow!("{e}"))?;
        let (app, device, stream) = (CString::new(app)?, CString::new(device)?, CString::new(stream)?);
        let spec = SampleSpec { format: PA_SAMPLE_FLOAT32LE, rate, channels };
        let attr = BufferAttr { maxlength: u32::MAX, tlength: u32::MAX, prebuf: u32::MAX, minreq: u32::MAX, fragsize };
        let mut error: c_int = 0;
        // SAFETY: the strings are NUL-terminated and live until the call returns (PulseAudio
        // copies them); `spec` and `attr` match pa_sample_spec and pa_buffer_attr and are read
        // during the call only; a null server and channel map ask for the defaults.
        let s = unsafe {
            (api.new)(
                std::ptr::null(),
                app.as_ptr(),
                PA_STREAM_RECORD,
                device.as_ptr(),
                stream.as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut error,
            )
        };
        if s.is_null() {
            return Err(anyhow!("{}", api.error(error)));
        }
        Ok(Self { api, stream: s })
    }

    /// Fill `buf` (blocking until it is).
    pub fn read(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut error: c_int = 0;
        // SAFETY: `stream` is a live pa_simple of ours (freed only on drop), and `buf` is valid
        // for writes of its whole length for the duration of the call.
        let r = unsafe { (self.api.read)(self.stream, buf.as_mut_ptr().cast(), buf.len(), &mut error) };
        if r < 0 {
            return Err(anyhow!("{}", self.api.error(error)));
        }
        Ok(())
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        // SAFETY: `stream` came from pa_simple_new, is not null, and is freed only here.
        unsafe { (self.api.free)(self.stream) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_library_is_an_error_not_a_crash() {
        assert!(Api::load("libno-such-pulse-simple.so.0").is_err());
    }

    #[test]
    #[ignore = "needs the PulseAudio client library (libpulse0)"]
    fn the_library_has_every_function() {
        Api::load(LIBRARY).unwrap();
    }
}
