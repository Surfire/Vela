//! Win32 clipboard bridge (`AddClipboardFormatListener`, `CF_UNICODETEXT`, `CF_DIB`)
//! setting `"ExcludeClipboardContentFromMonitorProcessing"` & `"CanIncludeInClipboardHistory" = 0`
//! so remote Vela clipboard pushes NEVER pollute Windows Clipboard History.

use anyhow::Result;
pub use vela_domain::ClipboardDedupRing;

/// Computes canonical SHA-256 hex digest for clipboard echo-loop deduplication via shared `vela-domain`.
pub fn clipboard_content_sha256_hex(bytes: &[u8]) -> String {
    vela_domain::sha256_hex(bytes)
}

/// Clipboard format names recognized by Windows Clipboard History (`Win+V`) and password managers.
pub const FMT_EXCLUDE_FROM_MONITOR: &str = "ExcludeClipboardContentFromMonitorProcessing";
pub const FMT_CAN_INCLUDE_IN_HISTORY: &str = "CanIncludeInClipboardHistory";
pub const FMT_CAN_UPLOAD_TO_CLOUD: &str = "CanUploadToCloudClipboard";

/// Writes UTF-8 text to the Windows clipboard (`CF_UNICODETEXT`) tagged to stay out of
/// Windows Clipboard History. No-op on non-Windows.
pub fn write_clipboard_text_transient(text: &str) -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::write_text_transient_win32(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Ok(())
    }
}

/// Writes image bytes (raw PNG or DIB) to the Windows clipboard tagged to stay out of
/// Windows Clipboard History. No-op on non-Windows.
pub fn write_clipboard_image_transient(mime: &str, bytes: &[u8]) -> Result<()> {
    #[cfg(windows)]
    {
        windows_impl::write_image_transient_win32(mime, bytes)
    }
    #[cfg(not(windows))]
    {
        let _ = (mime, bytes);
        Ok(())
    }
}

/// Reads plain Unicode text (`CF_UNICODETEXT`) from the Windows clipboard if not marked sensitive.
pub fn read_clipboard_text_if_safe() -> Option<String> {
    #[cfg(windows)]
    {
        windows_impl::read_text_if_safe_win32()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Registers a Win32 window handle to receive `WM_CLIPBOARDUPDATE` notifications.
#[cfg(windows)]
pub fn register_clipboard_listener(hwnd: windows::Win32::Foundation::HWND) -> Result<()> {
    use windows::Win32::System::DataExchange::AddClipboardFormatListener;
    unsafe { AddClipboardFormatListener(hwnd) }
        .map_err(|e| anyhow::anyhow!("AddClipboardFormatListener failed: {e}"))
}

/// Unregisters a Win32 window handle from `WM_CLIPBOARDUPDATE` notifications.
#[cfg(windows)]
pub fn unregister_clipboard_listener(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::System::DataExchange::RemoveClipboardFormatListener;
    unsafe {
        let _ = RemoveClipboardFormatListener(hwnd);
    }
}

/// Converts a 14-byte BMP header + DIB buffer into a raw `CF_DIB` slice (stripping `"BM"` file header if present).
pub fn strip_bmp_file_header(bytes: &[u8]) -> &[u8] {
    if bytes.len() > 14 && bytes[0] == b'B' && bytes[1] == b'M' {
        &bytes[14..]
    } else {
        bytes
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::{
        FMT_CAN_INCLUDE_IN_HISTORY, FMT_CAN_UPLOAD_TO_CLOUD, FMT_EXCLUDE_FROM_MONITOR,
        strip_bmp_file_header,
    };
    use anyhow::{Context, Result, bail};
    use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
    use windows_core::PCWSTR;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    struct GlobalLockGuard(HGLOBAL);
    impl Drop for GlobalLockGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = GlobalUnlock(self.0);
            }
        }
    }

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn reg_format(name: &str) -> u32 {
        let w = to_wide_null(name);
        unsafe { RegisterClipboardFormatW(PCWSTR::from_raw(w.as_ptr())) }
    }

    fn set_hglobal_format(format: u32, bytes: &[u8]) -> Result<()> {
        if format == 0 || bytes.is_empty() {
            return Ok(());
        }
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }
            .context("GlobalAlloc failed for clipboard payload")?;
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            bail!("GlobalLock failed");
        }
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
            let _ = GlobalUnlock(hmem);
        }
        if let Err(err) = unsafe { SetClipboardData(format, Some(HANDLE(hmem.0))) } {
            unsafe {
                let _ = GlobalFree(Some(hmem));
            }
            return Err(err).context("SetClipboardData failed");
        }
        Ok(())
    }

    fn set_history_exclusion_markers() {
        let zero_dword = 0u32.to_le_bytes();
        let _ = set_hglobal_format(reg_format(FMT_EXCLUDE_FROM_MONITOR), &zero_dword);
        let _ = set_hglobal_format(reg_format(FMT_CAN_INCLUDE_IN_HISTORY), &zero_dword);
        let _ = set_hglobal_format(reg_format(FMT_CAN_UPLOAD_TO_CLOUD), &zero_dword);
    }

    pub fn write_text_transient_win32(text: &str) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let wide = to_wide_null(text);
        let bytes = unsafe {
            std::slice::from_raw_parts(
                wide.as_ptr().cast::<u8>(),
                wide.len() * std::mem::size_of::<u16>(),
            )
        };
        unsafe { OpenClipboard(None) }.context("OpenClipboard failed")?;
        let _guard = ClipboardGuard;
        unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
        set_hglobal_format(u32::from(CF_UNICODETEXT.0), bytes)?;
        set_history_exclusion_markers();
        Ok(())
    }

    pub fn write_image_transient_win32(mime: &str, bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        unsafe { OpenClipboard(None) }.context("OpenClipboard failed")?;
        let _guard = ClipboardGuard;
        unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;

        if mime.eq_ignore_ascii_case("image/bmp") || mime.eq_ignore_ascii_case("image/x-dib") {
            let dib = strip_bmp_file_header(bytes);
            set_hglobal_format(u32::from(CF_DIB.0), dib)?;
        } else {
            let png_fmt = reg_format("PNG");
            set_hglobal_format(png_fmt, bytes)?;
        }
        set_history_exclusion_markers();
        Ok(())
    }

    pub fn read_text_if_safe_win32() -> Option<String> {
        let exclude_fmt = reg_format(FMT_EXCLUDE_FROM_MONITOR);
        if exclude_fmt != 0 && unsafe { IsClipboardFormatAvailable(exclude_fmt) }.is_ok() {
            return None;
        }
        let cf_unicode = u32::from(CF_UNICODETEXT.0);
        if unsafe { IsClipboardFormatAvailable(cf_unicode) }.is_err() {
            return None;
        }
        unsafe { OpenClipboard(None) }.ok()?;
        let _guard = ClipboardGuard;

        let handle = unsafe { GetClipboardData(cf_unicode) }.ok()?;
        let hmem = HGLOBAL(handle.0);
        let size_bytes = unsafe { GlobalSize(hmem) };
        if size_bytes < 2 {
            return None;
        }
        let ptr = unsafe { GlobalLock(hmem) };
        if ptr.is_null() {
            return None;
        }
        let _lock = GlobalLockGuard(hmem);
        let max_units = (size_bytes / 2).min(512 * 1024);
        let mut units = Vec::with_capacity(max_units.min(4096));
        for i in 0..max_units {
            let u = unsafe { std::ptr::read_unaligned(ptr.cast::<u16>().add(i)) };
            if u == 0 {
                break;
            }
            units.push(u);
        }
        let s = String::from_utf16_lossy(&units);
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_bmp_header_for_cf_dib() {
        let mut bmp = vec![b'B', b'M'];
        bmp.extend_from_slice(&[0u8; 12]);
        bmp.extend_from_slice(&[40, 0, 0, 0]); // BITMAPINFOHEADER.biSize
        assert_eq!(strip_bmp_file_header(&bmp), &[40, 0, 0, 0]);
        assert_eq!(strip_bmp_file_header(&[40, 0, 0, 0]), &[40, 0, 0, 0]);
    }

    #[test]
    fn shared_clipboard_dedup_ring_and_sha256_block_echoes() {
        let mut ring = ClipboardDedupRing::new(4);
        assert!(ring.check_and_record(b"vela-sync"));
        assert!(!ring.check_and_record(b"vela-sync"));
        assert!(ring.check_and_record(b"vela-next"));
        assert_eq!(clipboard_content_sha256_hex(b"").len(), 64);
    }
}
