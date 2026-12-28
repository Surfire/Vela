//! Thin C-ABI bindings over shared `vela_domain::updater` primitives (`plan_feed_urls`,
//! `validate_download_url`, `parse_and_verify_manifest`, and `DownloadSpeedWatchdog`).
//!
//! Every `extern "C"` entrypoint is wrapped in `ffi_guard` (`catch_unwind`), validates pointers
//! and UTF-8 fail-closed, never writes truncated JSON, and stores watchdog instances in a
//! poison-safe [`HandleTable`].

use std::ffi::{CStr, c_char};
use std::sync::{Arc, LazyLock, Mutex};

use vela_domain::{DownloadSpeedWatchdog, WatchdogAction};

use crate::{HandleTable, ffi_guard};

/// Watchdog action returned by `vela_updater_watchdog_step`: download throughput is healthy.
pub const VELA_WATCHDOG_CONTINUE: i32 = WatchdogAction::Continue as i32;
/// Watchdog action returned by `vela_updater_watchdog_step`: stalled or persistently too slow.
pub const VELA_WATCHDOG_STALL_ABORT: i32 = WatchdogAction::StallAbort as i32;

/// Opaque C handle for [`DownloadSpeedWatchdog`]. Actual values are monotonic non-zero IDs
/// stored in `WATCHDOG_HANDLES`, NEVER dereferenced as raw pointers.
#[repr(C)]
pub struct VelaUpdaterWatchdogHandle {
    _private: [u8; 0],
}

static WATCHDOG_HANDLES: LazyLock<HandleTable<Mutex<DownloadSpeedWatchdog>>> =
    LazyLock::new(HandleTable::new);

/// Reads a required NUL-terminated UTF-8 C string without trimming (preserves exact bytes for
/// cryptographic signature verification).
unsafe fn read_required_utf8<'a>(ptr: *const c_char) -> Option<&'a str> {
    if ptr.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().ok()
}

/// Reads an optional NUL-terminated UTF-8 C string.
/// - `Ok(None)` when `ptr` is null or empty/whitespace-only.
/// - `Ok(Some(s))` when `ptr` contains valid non-empty UTF-8.
/// - `Err(())` when `ptr` is non-null but not valid UTF-8 (fail-closed).
unsafe fn read_optional_utf8<'a>(ptr: *const c_char) -> Result<Option<&'a str>, ()> {
    if ptr.is_null() {
        return Ok(None);
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_str().map_err(|_| ())?;
    if s.trim().is_empty() {
        Ok(None)
    } else {
        Ok(Some(s))
    }
}

/// Copies `src` + NUL terminator into `out_buf` ONLY if the entire string fits (`src.len() < out_len`).
/// Returns bytes written (excluding NUL), or `0` on invalid buffer or insufficient capacity so
/// JSON payloads are never silently truncated into malformed JSON.
fn write_exact_c_string(src: &str, out_buf: *mut c_char, out_len: usize) -> usize {
    if out_buf.is_null() || out_len == 0 {
        return 0;
    }
    let bytes = src.as_bytes();
    if bytes.len() >= out_len {
        return 0;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out_buf.cast::<u8>(), bytes.len());
        *out_buf.add(bytes.len()) = 0;
    }
    bytes.len()
}

/// Plans ordered, origin-pinned HTTPS update feed URLs for `(channel, platform)` and optional
/// `mirror_prefixes_json` (may be NULL or empty). Writes a NUL-terminated compact JSON string
/// array into `out_buf`. Returns bytes written (excluding NUL), or `0` on error or buffer overflow.
///
/// # Safety
/// `channel` and `platform` must be valid NUL-terminated UTF-8 C strings; `mirror_prefixes_json`
/// may be NULL or a valid NUL-terminated UTF-8 C string; `out_buf` must be writable for `out_len`
/// bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_plan_urls(
    channel: *const c_char,
    platform: *const c_char,
    mirror_prefixes_json: *const c_char,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        if out_buf.is_null() || out_len == 0 {
            return 0;
        }
        let Some(ch) = (unsafe { read_required_utf8(channel) }) else {
            return 0;
        };
        let Some(plat) = (unsafe { read_required_utf8(platform) }) else {
            return 0;
        };
        let Ok(mirrors) = (unsafe { read_optional_utf8(mirror_prefixes_json) }) else {
            return 0;
        };
        let Ok(urls) = vela_domain::plan_feed_urls(ch, plat, mirrors) else {
            return 0;
        };
        let Ok(json) = serde_json::to_string(&urls) else {
            return 0;
        };
        write_exact_c_string(&json, out_buf, out_len)
    })
}

/// Validates a release download URL against Vela's pinned GitHub Releases origins and optional
/// `allowed_mirrors_json` (may be NULL or empty). Returns `true` iff allowed.
///
/// # Safety
/// `url` must be a valid NUL-terminated UTF-8 C string; `allowed_mirrors_json` may be NULL or a
/// valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_validate_url(
    url: *const c_char,
    allowed_mirrors_json: *const c_char,
) -> bool {
    ffi_guard(false, || {
        let Some(url_str) = (unsafe { read_required_utf8(url) }) else {
            return false;
        };
        let Ok(mirrors) = (unsafe { read_optional_utf8(allowed_mirrors_json) }) else {
            return false;
        };
        vela_domain::validate_download_url(url_str, mirrors).is_ok()
    })
}

/// Verifies a detached Ed25519 signature (`signature_b64`, hex or base64) over `manifest_json`,
/// validates channel, platform, SemVer, SHA-256, and URL allowlist, and writes normalized compact
/// JSON (`{"version","build","url","sha256","notes","min_os"}`) into `out_buf` (NUL-terminated).
/// Returns bytes written (excluding NUL), or `0` on failure or buffer overflow.
///
/// # Safety
/// All non-null string arguments must be valid NUL-terminated UTF-8 C strings; `out_buf` must be
/// writable for `out_len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_verify_manifest(
    manifest_json: *const c_char,
    signature_b64: *const c_char,
    expected_channel: *const c_char,
    expected_platform: *const c_char,
    out_buf: *mut c_char,
    out_len: usize,
) -> usize {
    ffi_guard(0, || {
        if out_buf.is_null() || out_len == 0 {
            return 0;
        }
        let Some(manifest) = (unsafe { read_required_utf8(manifest_json) }) else {
            return 0;
        };
        let Some(sig) = (unsafe { read_required_utf8(signature_b64) }) else {
            return 0;
        };
        let Some(channel) = (unsafe { read_required_utf8(expected_channel) }) else {
            return 0;
        };
        let Some(platform) = (unsafe { read_required_utf8(expected_platform) }) else {
            return 0;
        };
        let Ok(normalized) =
            vela_domain::parse_and_verify_manifest(manifest, sig, channel, platform)
        else {
            return 0;
        };
        write_exact_c_string(&normalized, out_buf, out_len)
    })
}

/// Creates a streaming download speed/stall watchdog handle backed by a thread-safe HandleTable.
///
/// # Safety
/// Returned handle must eventually be released via `vela_updater_watchdog_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_watchdog_new(
    min_bytes_per_sec: u64,
    grace_ms: u64,
    stall_window_ms: u64,
) -> *mut VelaUpdaterWatchdogHandle {
    ffi_guard(std::ptr::null_mut(), || {
        let wd = DownloadSpeedWatchdog::new(min_bytes_per_sec, grace_ms, stall_window_ms);
        WATCHDOG_HANDLES.insert_ptr(Arc::new(Mutex::new(wd)))
    })
}

/// Advances the download speed watchdog with monotonic timestamp `now_ms` and cumulative
/// `total_bytes`. Returns `VELA_WATCHDOG_CONTINUE` (`0`) or `VELA_WATCHDOG_STALL_ABORT` (`1`).
/// Returns `VELA_WATCHDOG_CONTINUE` (`0`) if `handle` is null or already freed.
///
/// # Safety
/// `handle` may be null or any value previously returned by `vela_updater_watchdog_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_watchdog_step(
    handle: *const VelaUpdaterWatchdogHandle,
    now_ms: u64,
    total_bytes: u64,
) -> i32 {
    ffi_guard(VELA_WATCHDOG_CONTINUE, || {
        let Some(entry) = WATCHDOG_HANDLES.get_ptr(handle) else {
            return VELA_WATCHDOG_CONTINUE;
        };
        let mut wd = entry.lock().unwrap_or_else(|e| e.into_inner());
        wd.step(now_ms, total_bytes) as i32
    })
}

/// Destroys a watchdog handle. NULL or double-free is a safe no-op.
///
/// # Safety
/// `handle` may be null or any value previously returned by `vela_updater_watchdog_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vela_updater_watchdog_free(handle: *mut VelaUpdaterWatchdogHandle) {
    ffi_guard((), || {
        let _ = WATCHDOG_HANDLES.remove_ptr(handle);
    });
}

#[cfg(target_os = "android")]
pub(crate) fn watchdog_new_jlong(
    min_bytes_per_sec: u64,
    grace_ms: u64,
    stall_window_ms: u64,
) -> jni::sys::jlong {
    let wd = DownloadSpeedWatchdog::new(min_bytes_per_sec, grace_ms, stall_window_ms);
    WATCHDOG_HANDLES.insert_jlong(Arc::new(Mutex::new(wd)))
}

#[cfg(target_os = "android")]
pub(crate) fn watchdog_step_jlong(
    handle: jni::sys::jlong,
    now_ms: u64,
    total_bytes: u64,
) -> i32 {
    let Some(entry) = WATCHDOG_HANDLES.get_jlong(handle) else {
        return VELA_WATCHDOG_CONTINUE;
    };
    let mut wd = entry.lock().unwrap_or_else(|e| e.into_inner());
    wd.step(now_ms, total_bytes) as i32
}

#[cfg(target_os = "android")]
pub(crate) fn watchdog_free_jlong(handle: jni::sys::jlong) {
    let _ = WATCHDOG_HANDLES.remove_jlong(handle);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn plan_urls_c_abi_returns_pinned_json_array_and_rejects_ssrf_and_small_buffers() {
        let ch = CString::new("stable").unwrap();
        let plat = CString::new("macos").unwrap();
        let mut buf = vec![0i8; 4096];

        let n = unsafe {
            vela_updater_plan_urls(
                ch.as_ptr(),
                plat.as_ptr(),
                std::ptr::null(),
                buf.as_mut_ptr(),
                buf.len(),
            )
        };
        assert!(n > 0);
        let json = unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap();
        let urls: Vec<String> = serde_json::from_str(json).expect("valid JSON array");
        assert!(
            urls.iter()
                .any(|u| u.starts_with("https://fastly.jsdelivr.net/gh/Surfire/Vela@update-feed/"))
        );
        assert!(
            urls.iter()
                .any(|u| u == "https://raw.githubusercontent.com/Surfire/Vela/update-feed/macos-stable.json")
        );

        // Buffer too small must return 0 instead of truncated invalid JSON.
        let mut tiny = [0i8; 16];
        assert_eq!(
            unsafe {
                vela_updater_plan_urls(
                    ch.as_ptr(),
                    plat.as_ptr(),
                    std::ptr::null(),
                    tiny.as_mut_ptr(),
                    tiny.len(),
                )
            },
            0
        );

        // SSRF / localhost mirror prefix must fail closed.
        let bad_mirrors = CString::new(r#"["https://127.0.0.1/"]"#).unwrap();
        assert_eq!(
            unsafe {
                vela_updater_plan_urls(
                    ch.as_ptr(),
                    plat.as_ptr(),
                    bad_mirrors.as_ptr(),
                    buf.as_mut_ptr(),
                    buf.len(),
                )
            },
            0
        );

        // Null args fail closed cleanly.
        assert_eq!(
            unsafe {
                vela_updater_plan_urls(
                    std::ptr::null(),
                    plat.as_ptr(),
                    std::ptr::null(),
                    buf.as_mut_ptr(),
                    buf.len(),
                )
            },
            0
        );
    }

    #[test]
    fn validate_url_c_abi_enforces_pinned_origins_and_mirror_allowlist() {
        let official = CString::new(
            "https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.dmg",
        )
        .unwrap();
        let mirrored = CString::new(
            "https://gh-proxy.org/https://github.com/Surfire/Vela/releases/download/v0.8.2/Vela-0.8.2.dmg",
        )
        .unwrap();
        let spoof =
            CString::new("https://evil.example/Surfire/Vela/releases/download/v0.8.2/a.dmg")
                .unwrap();
        let mirrors = CString::new(r#"["https://gh-proxy.org/"]"#).unwrap();

        assert!(unsafe { vela_updater_validate_url(official.as_ptr(), std::ptr::null()) });
        assert!(
            !unsafe { vela_updater_validate_url(mirrored.as_ptr(), std::ptr::null()) },
            "mirror URL must be rejected when no mirrors are authorized"
        );
        assert!(unsafe { vela_updater_validate_url(mirrored.as_ptr(), mirrors.as_ptr()) });
        assert!(!unsafe { vela_updater_validate_url(spoof.as_ptr(), mirrors.as_ptr()) });
        assert!(!unsafe { vela_updater_validate_url(std::ptr::null(), std::ptr::null()) });
    }

    #[test]
    fn verify_manifest_c_abi_rejects_null_and_invalid_signature_fail_closed() {
        let manifest = CString::new(
            r#"{"version":"0.8.3","build":"83","channel":"stable","platform":"macos","url":"https://github.com/Surfire/Vela/releases/download/v0.8.3/Vela.dmg","sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
        )
        .unwrap();
        let bad_sig = CString::new("deadbeef").unwrap();
        let ch = CString::new("stable").unwrap();
        let plat = CString::new("macos").unwrap();
        let mut buf = vec![0i8; 2048];

        assert_eq!(
            unsafe {
                vela_updater_verify_manifest(
                    manifest.as_ptr(),
                    bad_sig.as_ptr(),
                    ch.as_ptr(),
                    plat.as_ptr(),
                    buf.as_mut_ptr(),
                    buf.len(),
                )
            },
            0
        );
        assert_eq!(
            unsafe {
                vela_updater_verify_manifest(
                    std::ptr::null(),
                    bad_sig.as_ptr(),
                    ch.as_ptr(),
                    plat.as_ptr(),
                    buf.as_mut_ptr(),
                    buf.len(),
                )
            },
            0
        );
    }

    #[test]
    fn watchdog_c_abi_lifecycle_detects_stall_and_handles_double_free() {
        let wd = unsafe { vela_updater_watchdog_new(50_000, 3_000, 5_000) };
        assert!(!wd.is_null());

        // Start + healthy progress stays Continue.
        assert_eq!(
            unsafe { vela_updater_watchdog_step(wd, 1_000, 0) },
            VELA_WATCHDOG_CONTINUE
        );
        assert_eq!(
            unsafe { vela_updater_watchdog_step(wd, 2_000, 100_000) },
            VELA_WATCHDOG_CONTINUE
        );
        assert_eq!(
            unsafe { vela_updater_watchdog_step(wd, 4_500, 350_000) },
            VELA_WATCHDOG_CONTINUE
        );

        // Zero progress for >= stall_window_ms (5000ms) triggers StallAbort.
        assert_eq!(
            unsafe { vela_updater_watchdog_step(wd, 9_600, 350_000) },
            VELA_WATCHDOG_STALL_ABORT
        );

        // Free, double-free, step-after-free, and null handle must all be safe.
        unsafe { vela_updater_watchdog_free(wd) };
        unsafe { vela_updater_watchdog_free(wd) };
        unsafe { vela_updater_watchdog_free(std::ptr::null_mut()) };
        assert_eq!(
            unsafe { vela_updater_watchdog_step(wd, 20_000, 350_000) },
            VELA_WATCHDOG_CONTINUE
        );
        assert_eq!(
            unsafe { vela_updater_watchdog_step(std::ptr::null(), 20_000, 0) },
            VELA_WATCHDOG_CONTINUE
        );
    }
}
