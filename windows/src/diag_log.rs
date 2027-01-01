//! Privacy-redacted rolling diagnostics logger and UTF-8 diagnostics bundle exporter for Vela
//! Windows Host (`%LOCALAPPDATA%\Vela\logs\vela-host.log` in desktop mode, or
//! `%ProgramData%\Vela\logs\vela-host.log` in service mode).

use crate::config::{self, HostConfig};
use crate::display::vdd::{VddDriverKind, detect_installed_vdd_driver};
use crate::display::{self, MonitorDescriptor};
use anyhow::{Context, Result};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing_subscriber::fmt::MakeWriter;

/// Maximum size of the active rolling log file before rotating into `vela-host.prev.log` (2 MiB).
pub const MAX_LOG_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum rolling log tail included in an exported diagnostics bundle (~512 KiB).
pub const EXPORT_TAIL_BYTES: usize = 512 * 1024;

/// Active rolling log file name.
pub const ACTIVE_LOG_FILENAME: &str = "vela-host.log";

/// Previous rotated rolling log file name (1-file rotation).
pub const PREV_LOG_FILENAME: &str = "vela-host.prev.log";

/// Returns `%LOCALAPPDATA%\Vela\logs` in desktop mode or `%ProgramData%\Vela\logs` in service mode
/// on Windows (falling back to `app_data_dir()/logs` on non-Windows hosts).
pub fn default_log_dir(is_service: bool) -> PathBuf {
    #[cfg(windows)]
    {
        if is_service {
            return config::program_data_dir().join("logs");
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local).join("Vela").join("logs");
        }
        config::app_data_dir().join("logs")
    }
    #[cfg(not(windows))]
    {
        let _ = is_service;
        config::app_data_dir().join("logs")
    }
}

/// Returns the active rolling log file path (`vela-host.log`).
pub fn active_log_path(is_service: bool) -> PathBuf {
    default_log_dir(is_service).join(ACTIVE_LOG_FILENAME)
}

/// Returns the rotated previous log file path (`vela-host.prev.log`).
pub fn prev_log_path(is_service: bool) -> PathBuf {
    default_log_dir(is_service).join(PREV_LOG_FILENAME)
}

/// Best-effort stderr `MakeWriter` that never fails when `#![windows_subsystem = "windows"]` has
/// no attached console, ensuring `MakeWriterExt::and` always forwards every event to the rolling
/// file writer.
#[derive(Clone, Copy, Debug, Default)]
pub struct BestEffortStderr;

pub struct BestEffortStderrWriter;

impl Write for BestEffortStderrWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let _ = io::stderr().write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = io::stderr().flush();
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for BestEffortStderr {
    type Writer = BestEffortStderrWriter;

    fn make_writer(&'a self) -> Self::Writer {
        BestEffortStderrWriter
    }
}

struct RollingLogState {
    log_path: PathBuf,
    prev_path: PathBuf,
    max_bytes: u64,
    current_bytes: u64,
    file: Option<File>,
}

impl RollingLogState {
    fn new(log_path: PathBuf, prev_path: PathBuf, max_bytes: u64) -> Self {
        Self {
            log_path,
            prev_path,
            max_bytes: max_bytes.max(1024),
            current_bytes: 0,
            file: None,
        }
    }

    fn ensure_open(&mut self) -> Option<&mut File> {
        if self.file.is_none() {
            if let Some(parent) = self.log_path.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = fs::create_dir_all(parent);
            }
            if let Ok(file) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.log_path)
            {
                self.current_bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
                self.file = Some(file);
            }
        }
        self.file.as_mut()
    }

    fn rotate(&mut self) {
        if let Some(mut f) = self.file.take() {
            let _ = f.flush();
        }
        let _ = fs::remove_file(&self.prev_path);
        if self.log_path.exists() {
            let _ = fs::rename(&self.log_path, &self.prev_path);
        }
        if let Ok(file) = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.log_path)
        {
            self.current_bytes = 0;
            self.file = Some(file);
        }
    }

    fn write_redacted(&mut self, raw: &[u8]) {
        if raw.is_empty() {
            return;
        }
        let lossy = String::from_utf8_lossy(raw);
        let redacted = redact_sensitive_text(&lossy);
        let bytes = redacted.as_bytes();

        if self.ensure_open().is_none() {
            return;
        }
        if self.current_bytes > 0
            && self.current_bytes.saturating_add(bytes.len() as u64) > self.max_bytes
        {
            self.rotate();
        }
        if let Some(file) = self.ensure_open()
            && file.write_all(bytes).is_ok()
        {
            self.current_bytes = self.current_bytes.saturating_add(bytes.len() as u64);
        }
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }
}

/// Zero-dependency rolling file `MakeWriter` bounded at 2 MiB with 1 previous rotation
/// (`vela-host.prev.log`) and real-time sensitive-text redaction.
#[derive(Clone)]
pub struct RollingLogWriter {
    state: Arc<Mutex<RollingLogState>>,
}

impl RollingLogWriter {
    /// Creates a rolling writer targeting the default OS log directory (`vela-host.log` +
    /// `vela-host.prev.log`, bounded at `MAX_LOG_FILE_BYTES`).
    pub fn new(is_service: bool) -> Self {
        Self::with_paths(
            active_log_path(is_service),
            prev_log_path(is_service),
            MAX_LOG_FILE_BYTES,
        )
    }

    /// Creates a rolling writer with explicit file paths and byte cap (useful for tests).
    pub fn with_paths(log_path: PathBuf, prev_path: PathBuf, max_bytes: u64) -> Self {
        Self {
            state: Arc::new(Mutex::new(RollingLogState::new(
                log_path, prev_path, max_bytes,
            ))),
        }
    }

    /// Flushes any buffered bytes to the OS file handle.
    pub fn flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.flush();
        }
    }
}

/// Per-event line buffer returned by [`RollingLogWriter::make_writer`].
pub struct RollingLineWriter {
    state: Arc<Mutex<RollingLogState>>,
    buf: Vec<u8>,
}

impl Write for RollingLineWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            if let Ok(mut guard) = self.state.lock() {
                guard.write_redacted(&self.buf);
                guard.flush();
            }
            self.buf.clear();
        }
        Ok(())
    }
}

impl Drop for RollingLineWriter {
    fn drop(&mut self) {
        if !self.buf.is_empty()
            && let Ok(mut guard) = self.state.lock()
        {
            guard.write_redacted(&self.buf);
        }
    }
}

impl<'a> MakeWriter<'a> for RollingLogWriter {
    type Writer = RollingLineWriter;

    fn make_writer(&'a self) -> Self::Writer {
        RollingLineWriter {
            state: Arc::clone(&self.state),
            buf: Vec::with_capacity(256),
        }
    }
}

// ---- Pure Privacy Redaction ----

fn is_sensitive_key_name(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "token"
            | "pairing_token"
            | "secret"
            | "key"
            | "password"
            | "pass"
            | "auth"
            | "authorization"
            | "p2p_endpoint_id"
            | "fingerprint"
    ) || lower.ends_with("_token")
        || lower.ends_with("_secret")
        || lower.ends_with("_key")
        || lower.ends_with("_password")
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_secret_value_delim(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b',' | b';' | b'&' | b')' | b']' | b'}' | b'"' | b'\'' | b'<' | b'>'
        )
}

fn redact_secrets_pass(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // 1. JSON string key-value: `"key" : "value"`
        if bytes[i] == b'"'
            && let Some(end_quote_rel) = bytes[i + 1..].iter().position(|&b| b == b'"')
        {
            let key_start = i + 1;
            let key_end = key_start + end_quote_rel;
            let key = &input[key_start..key_end];
            if !key.is_empty() && key.bytes().all(is_ident_byte) && is_sensitive_key_name(key) {
                let mut j = key_end + 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < len && bytes[j] == b':' {
                    j += 1;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < len && bytes[j] == b'"' {
                        let mut val_end = j + 1;
                        while val_end < len {
                            if bytes[val_end] == b'\\' && val_end + 1 < len {
                                val_end += 2;
                                continue;
                            }
                            if bytes[val_end] == b'"' {
                                break;
                            }
                            val_end += 1;
                        }
                        if val_end < len && bytes[val_end] == b'"' {
                            out.push_str(&input[i..=j]);
                            out.push_str("[REDACTED]\"");
                            i = val_end + 1;
                            continue;
                        }
                    }
                }
            }
        }

        // 2. Word-bounded `Bearer <token>` or `<sensitive_key>=<value>`
        let at_word_start = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if at_word_start && bytes[i].is_ascii_alphabetic() {
            let mut key_end = i;
            while key_end < len
                && (bytes[key_end].is_ascii_alphanumeric() || bytes[key_end] == b'_')
            {
                key_end += 1;
            }
            let key = &input[i..key_end];

            // `Bearer <token>`
            if key.eq_ignore_ascii_case("bearer")
                && key_end < len
                && bytes[key_end].is_ascii_whitespace()
            {
                let mut val_start = key_end;
                while val_start < len && matches!(bytes[val_start], b' ' | b'\t') {
                    val_start += 1;
                }
                let mut val_end = val_start;
                while val_end < len && !is_secret_value_delim(bytes[val_end]) {
                    val_end += 1;
                }
                if val_end > val_start {
                    out.push_str(&input[i..val_start]);
                    out.push_str("[REDACTED]");
                    i = val_end;
                    continue;
                }
            }

            // `<key>=<value>` or `<key>="<value>"` or `<key>='<value>'`
            if is_sensitive_key_name(key) && key_end < len && bytes[key_end] == b'=' {
                let eq_pos = key_end;
                let mut val_start = eq_pos + 1;
                if val_start < len && matches!(bytes[val_start], b'"' | b'\'') {
                    let quote = bytes[val_start];
                    let mut val_end = val_start + 1;
                    while val_end < len && bytes[val_end] != quote {
                        if bytes[val_end] == b'\\' && val_end + 1 < len {
                            val_end += 2;
                            continue;
                        }
                        val_end += 1;
                    }
                    if val_end < len && bytes[val_end] == quote {
                        out.push_str(&input[i..=val_start]);
                        out.push_str("[REDACTED]");
                        out.push(quote as char);
                        i = val_end + 1;
                        continue;
                    }
                } else {
                    while val_start < len && matches!(bytes[val_start], b' ' | b'\t') {
                        val_start += 1;
                    }
                    let mut val_end = val_start;
                    while val_end < len && !is_secret_value_delim(bytes[val_end]) {
                        val_end += 1;
                    }
                    if val_end > val_start {
                        out.push_str(&input[i..val_start]);
                        out.push_str("[REDACTED]");
                        i = val_end;
                        continue;
                    }
                }
            }
        }

        // Advance one UTF-8 char
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn is_valid_ipv4_str(s: &str) -> bool {
    let mut parts = s.split('.');
    let mut count = 0usize;
    for part in parts.by_ref() {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        if part.parse::<u8>().is_err() {
            return false;
        }
        count += 1;
    }
    count == 4
}

fn is_valid_ipv6_core(s: &str) -> bool {
    // Strip optional `%zone_id`
    let core = match s.find('%') {
        Some(pos) => {
            let zone = &s[pos + 1..];
            if zone.is_empty()
                || !zone
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return false;
            }
            &s[..pos]
        }
        None => s,
    };

    if core.len() < 2 || !core.contains(':') {
        return false;
    }
    // Reject bare `::` without brackets unless it's `::1` or similar (handled by caller/length).
    if core == "::" {
        return false;
    }
    // Never treat timestamps like `16:53:39` (no `::`, only 2 colons) as IPv6.
    let colon_count = core.bytes().filter(|&b| b == b':').count();
    let has_double = core.contains("::");
    if !has_double && colon_count < 6 {
        return false;
    }
    if has_double && core.matches("::").count() > 1 {
        return false;
    }
    if core.contains(":::") {
        return false;
    }
    // Must not start/end with single colon (only `::` allowed at ends).
    if (core.starts_with(':') && !core.starts_with("::"))
        || (core.ends_with(':') && !core.ends_with("::"))
    {
        return false;
    }

    // Validate segments on left and right of optional `::`.
    let validate_side = |side: &str, allow_ipv4_tail: bool| -> Option<usize> {
        if side.is_empty() {
            return Some(0);
        }
        let segs: Vec<&str> = side.split(':').collect();
        let mut groups = 0usize;
        for (idx, seg) in segs.iter().enumerate() {
            if seg.is_empty() {
                return None;
            }
            if allow_ipv4_tail && idx + 1 == segs.len() && seg.contains('.') {
                if !is_valid_ipv4_str(seg) {
                    return None;
                }
                groups += 2;
            } else {
                if seg.len() > 4 || !seg.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                groups += 1;
            }
        }
        Some(groups)
    };

    if let Some((left, right)) = core.split_once("::") {
        let (Some(l), Some(r)) = (validate_side(left, false), validate_side(right, true)) else {
            return false;
        };
        let total = l + r;
        (1..=7).contains(&total)
    } else {
        validate_side(core, true) == Some(8)
    }
}

fn is_ipv6_token_char(b: u8) -> bool {
    b.is_ascii_hexdigit() || matches!(b, b':' | b'.' | b'%')
}

fn redact_ipv6_pass(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        // Bracketed IPv6: `[fe80::1]` or `[::1]`
        if bytes[i] == b'['
            && let Some(close_rel) = bytes[i + 1..].iter().position(|&b| b == b']')
        {
            let inner = &input[i + 1..i + 1 + close_rel];
            if inner == "::" || is_valid_ipv6_core(inner) {
                out.push_str("[[REDACTED_IPV6]]");
                i = i + 1 + close_rel + 1;
                continue;
            }
        }

        // Unbracketed IPv6 token at boundary (not preceded by identifier char or `:`)
        let prev_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric()
                && bytes[i - 1] != b'_'
                && bytes[i - 1] != b':');
        if prev_ok
            && (bytes[i].is_ascii_hexdigit()
                || (bytes[i] == b':' && i + 1 < len && bytes[i + 1] == b':'))
        {
            let mut end = i;
            let mut in_zone = false;
            while end < len {
                let b = bytes[end];
                if b == b'%' {
                    in_zone = true;
                    end += 1;
                } else if in_zone {
                    if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                        end += 1;
                    } else {
                        break;
                    }
                } else if is_ipv6_token_char(b) {
                    end += 1;
                } else {
                    break;
                }
            }
            // Strip trailing punctuation like `.` or `:` that may end a sentence
            let mut cand_end = end;
            while cand_end > i && bytes[cand_end - 1] == b'.' {
                cand_end -= 1;
            }
            if cand_end > i
                && bytes[cand_end - 1] == b':'
                && !(cand_end >= i + 2 && bytes[cand_end - 2] == b':')
            {
                cand_end -= 1;
            }
            // Ensure token is not immediately followed by non-hex identifier chars (e.g. `dead::beef_var` or `std::io`)
            let next_is_ident = cand_end < len
                && (bytes[cand_end].is_ascii_alphanumeric() || bytes[cand_end] == b'_');
            if !next_is_ident && cand_end > i {
                let cand = &input[i..cand_end];
                if is_valid_ipv6_core(cand) {
                    out.push_str("[REDACTED_IPV6]");
                    i = cand_end;
                    continue;
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn redact_ipv4_pass(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        let prev_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric()
                && bytes[i - 1] != b'.'
                && bytes[i - 1] != b'_');
        if prev_ok && bytes[i].is_ascii_digit() {
            let mut end = i;
            while end < len && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let cand_end = if end > i && bytes[end - 1] == b'.' {
                end - 1
            } else {
                end
            };
            let next_ok = cand_end == len
                || (!bytes[cand_end].is_ascii_alphanumeric()
                    && bytes[cand_end] != b'.'
                    && bytes[cand_end] != b'_');
            if next_ok && cand_end > i {
                let cand = &input[i..cand_end];
                if is_valid_ipv4_str(cand) {
                    out.push_str("[REDACTED_IPV4]");
                    i = cand_end;
                    continue;
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Redacts sensitive credentials and network identifiers (pairing tokens, `token=...`,
/// `secret=...`, `key=...`, JSON secret fields, Bearer tokens, IPv4, and IPv6 addresses) while
/// preserving resolutions (`2960x1848`), Win32 error codes, VDD driver names, and timestamps.
pub fn redact_sensitive_text(raw: &str) -> String {
    let step1 = redact_secrets_pass(raw);
    let step2 = redact_ipv6_pass(&step1);
    redact_ipv4_pass(&step2)
}

// ---- UTC Timestamp Formatting (Zero Dependencies) ----

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    // Howard Hinnant's civil_from_days algorithm (exact proleptic Gregorian calendar).
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

fn format_utc_timestamps(unix_secs: u64) -> (String, String) {
    let days = (unix_secs / 86_400) as i64;
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;
    let (year, month, day) = civil_from_days(days);
    let file_stamp = format!("{year:04}{month:02}{day:02}-{hour:02}{min:02}{sec:02}");
    let iso_stamp = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z");
    (file_stamp, iso_stamp)
}

fn read_tail_bytes(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let take = (len as usize).min(max_bytes);
    if take == 0 {
        return Some(Vec::new());
    }
    let start = len.saturating_sub(take as u64);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity(take);
    file.take(take as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn read_rolling_log_tail(log_path: &Path, prev_path: &Path, max_bytes: usize) -> String {
    let cur = read_tail_bytes(log_path, max_bytes).unwrap_or_default();
    let mut combined = if cur.len() < max_bytes {
        let remaining = max_bytes - cur.len();
        let mut prev = read_tail_bytes(prev_path, remaining).unwrap_or_default();
        prev.extend_from_slice(&cur);
        prev
    } else {
        cur
    };

    if combined.is_empty() {
        return "(no rolling log entries recorded yet)\n".to_string();
    }

    // If we truncated mid-line at the start of the tail window, advance to the first newline
    // unless that would discard everything.
    if combined.len() >= max_bytes
        && let Some(nl) = combined.iter().position(|&b| b == b'\n')
        && nl + 1 < combined.len()
    {
        combined.drain(..=nl);
    }

    let lossy = String::from_utf8_lossy(&combined);
    redact_sensitive_text(&lossy)
}

fn detect_os_version_label() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{
            HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY, RRF_RT_REG_SZ, RegCloseKey,
            RegGetValueW, RegOpenKeyExW,
        };
        use windows::core::{PCWSTR, w};

        fn reg_sz(hkey: HKEY, name: PCWSTR) -> String {
            let mut buf = [0u16; 128];
            let mut bytes = (buf.len() * std::mem::size_of::<u16>()) as u32;
            let rc = unsafe {
                RegGetValueW(
                    hkey,
                    PCWSTR::null(),
                    name,
                    RRF_RT_REG_SZ,
                    None,
                    Some(buf.as_mut_ptr().cast()),
                    Some(&mut bytes),
                )
            };
            if rc == ERROR_SUCCESS {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..len])
            } else {
                String::new()
            }
        }

        let mut hkey = HKEY::default();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion"),
                Some(0),
                KEY_READ | KEY_WOW64_64KEY,
                &mut hkey,
            )
        };
        if rc == ERROR_SUCCESS {
            let product = reg_sz(hkey, w!("ProductName"));
            let display_ver = reg_sz(hkey, w!("DisplayVersion"));
            let build = reg_sz(hkey, w!("CurrentBuildNumber"));
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            if !build.is_empty() {
                return format!(
                    "{} {} (Build {}) / {}",
                    if product.is_empty() {
                        "Windows"
                    } else {
                        &product
                    },
                    display_ver,
                    build,
                    std::env::consts::ARCH
                );
            }
        }
    }
    format!("{} / {}", std::env::consts::OS, std::env::consts::ARCH)
}

#[allow(clippy::too_many_arguments)]
fn format_diagnostics_bundle(
    iso_stamp: &str,
    is_service: bool,
    monitors: &[MonitorDescriptor],
    vdd_driver: VddDriverKind,
    cfg: &HostConfig,
    extra_header: &[(&str, String)],
    log_tail: &str,
    service_log_tail: Option<&str>,
) -> String {
    let mut out = String::with_capacity(4096 + log_tail.len());
    out.push_str("=== Vela Windows Host Diagnostics ===\n");
    out.push_str(&format!("Vela Version: {}\n", env!("CARGO_PKG_VERSION")));
    out.push_str(&format!("OS / Arch: {}\n", detect_os_version_label()));
    out.push_str(&format!(
        "Runtime Mode: {}\n",
        if is_service { "service" } else { "desktop" }
    ));
    out.push_str(&format!("Exported At (UTC): {iso_stamp}\n"));

    for (k, v) in extra_header {
        let safe_val = redact_sensitive_text(v);
        out.push_str(&format!("{k}: {safe_val}\n"));
    }

    out.push_str("\n--- Virtual Display Driver ---\n");
    out.push_str(&format!(
        "Detected VDD Driver: {:?} ({})\n",
        vdd_driver,
        vdd_driver.display_name()
    ));

    out.push_str("\n--- HostConfig Summary ---\n");
    out.push_str(&format!("port: {}\n", cfg.port));
    out.push_str(&format!(
        "prefer_virtual_display: {}\n",
        cfg.prefer_virtual_display
    ));
    out.push_str(&format!(
        "auto_detach_virtual_display: {}\n",
        cfg.auto_detach_virtual_display
    ));
    out.push_str(&format!(
        "virtual_display_as_primary: {}\n",
        cfg.virtual_display_as_primary
    ));
    out.push_str(&format!("auto_update: {}\n", cfg.auto_update));
    out.push_str(&format!("launch_at_login: {}\n", cfg.launch_at_login));
    out.push_str(&format!("clipboard_sync: {}\n", cfg.clipboard_sync));
    out.push_str(&format!("audio_enabled: {}\n", cfg.audio_enabled));
    out.push_str(&format!("p2p_enabled: {}\n", cfg.p2p_enabled));
    out.push_str(&format!(
        "custom_relay_configured: {}\n",
        !cfg.custom_relay_url.trim().is_empty()
    ));
    out.push_str(&format!(
        "update_channel: {}\n",
        cfg.update_channel.as_str()
    ));
    out.push_str(&format!("language: {}\n", cfg.language));

    out.push_str("\n--- Enumerated Monitors ---\n");
    if monitors.is_empty() {
        out.push_str("(no active monitors enumerated)\n");
    } else {
        for (idx, m) in monitors.iter().enumerate() {
            out.push_str(&format!(
                "[#{idx}] device='{}' adapter='{}' bounds=({}, {}, {}x{}) refresh={}Hz scale={}x is_primary={} is_virtual={}\n",
                m.device_name,
                m.adapter_string,
                m.left,
                m.top,
                m.width,
                m.height,
                m.refresh_hz,
                m.scale,
                m.is_primary,
                m.is_virtual
            ));
        }
    }

    out.push_str("\n--- Rolling Log Tail (redacted, last ~512 KB) ---\n");
    out.push_str(log_tail);
    if !log_tail.ends_with('\n') {
        out.push('\n');
    }

    if let Some(svc_tail) = service_log_tail {
        out.push_str("\n--- Service Agent Log Tail (redacted, last ~512 KB) ---\n");
        out.push_str(svc_tail);
        if !svc_tail.ends_with('\n') {
            out.push('\n');
        }
    }

    out
}

/// Exports a clean, privacy-redacted UTF-8 diagnostics bundle
/// `vela-windows-diagnostics-<timestamp>.log` into the Vela logs directory.
pub fn export_diagnostics_log(extra_header: &[(&str, String)]) -> Result<PathBuf> {
    let is_service = crate::service::is_running_as_system();
    let log_dir = default_log_dir(is_service);
    let cur_log = active_log_path(is_service);
    let prev_log = prev_log_path(is_service);
    let cfg = HostConfig::load_default().unwrap_or_default();
    let monitors = display::enumerate_monitors();
    let vdd_driver = detect_installed_vdd_driver();

    // When invoked from desktop companion UI while VelaHostService is active, also include the
    // read-only service log tail from `%ProgramData%\Vela\logs` if present.
    let service_tail = if !is_service {
        let svc_log = active_log_path(true);
        let svc_prev = prev_log_path(true);
        if svc_log != cur_log && (svc_log.exists() || svc_prev.exists()) {
            Some(read_rolling_log_tail(
                &svc_log,
                &svc_prev,
                EXPORT_TAIL_BYTES,
            ))
        } else {
            None
        }
    } else {
        None
    };

    export_diagnostics_log_to(
        &log_dir,
        &cur_log,
        &prev_log,
        is_service,
        &monitors,
        vdd_driver,
        &cfg,
        extra_header,
        service_tail.as_deref(),
    )
}

/// Testable diagnostics exporter writing into explicit directories/inputs.
#[allow(clippy::too_many_arguments)]
pub fn export_diagnostics_log_to(
    out_dir: &Path,
    log_path: &Path,
    prev_path: &Path,
    is_service: bool,
    monitors: &[MonitorDescriptor],
    vdd_driver: VddDriverKind,
    cfg: &HostConfig,
    extra_header: &[(&str, String)],
    service_log_tail: Option<&str>,
) -> Result<PathBuf> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("failed to create diagnostics dir {}", out_dir.display()))?;

    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (file_stamp, iso_stamp) = format_utc_timestamps(unix_secs);
    let tail = read_rolling_log_tail(log_path, prev_path, EXPORT_TAIL_BYTES);
    let body = format_diagnostics_bundle(
        &iso_stamp,
        is_service,
        monitors,
        vdd_driver,
        cfg,
        extra_header,
        &tail,
        service_log_tail,
    );

    let out_path = out_dir.join(format!("vela-windows-diagnostics-{file_stamp}.log"));
    fs::write(&out_path, body.as_bytes())
        .with_context(|| format!("failed to write diagnostics log {}", out_path.display()))?;
    Ok(out_path)
}

/// Opens Windows File Explorer selecting `path` (`explorer.exe /select,"<path>"`).
/// No-op on non-Windows hosts.
pub fn reveal_in_explorer(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
            .with_context(|| format!("failed to open Explorer for {}", path.display()))?;
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_log_dir(tag: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vela-win-diag-log-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn redacts_tokens_secrets_keys_and_ips_while_preserving_diagnostics() {
        let raw = concat!(
            "2026-12-12T16:53:39.123456Z INFO vela_win::vdd: Configured SudoMaker Virtual Display ",
            "2960x1848@120Hz (1848x2960) ChangeDisplaySettingsExW code=-2 (0x80070057) ",
            "lan=192.168.1.42 ts=100.64.8.9:47890 ipv6=fe80::1a2b:3c4d%12 ",
            "bracketed=[2001:db8::8a2e:370:7334]:47890 full=2001:0db8:85a3:0000:0000:8a2e:0370:7334 ",
            "token=abc123XYZ pairing_token=pair-9988 secret=s3cr3t! key=privKey42 ",
            "Authorization: Bearer eyJhbGciOi.payload.sig ",
            "{\"pairing_token\":\"json-tok-77\",\"api_key\":\"k-999\",\"res\":\"2960x1848\"} ",
            "keyframe=true build=10.0.22631.4317 v0.6.2"
        );

        let out = redact_sensitive_text(raw);

        // Must redact all secrets & IPs
        assert!(!out.contains("192.168.1.42"), "IPv4 leaked: {out}");
        assert!(!out.contains("100.64.8.9"), "Tailscale IPv4 leaked: {out}");
        assert!(
            !out.contains("fe80::1a2b:3c4d"),
            "Link-local IPv6 leaked: {out}"
        );
        assert!(
            !out.contains("2001:db8::8a2e:370:7334"),
            "Bracketed IPv6 leaked: {out}"
        );
        assert!(
            !out.contains("2001:0db8:85a3:0000:0000:8a2e:0370:7334"),
            "Full IPv6 leaked: {out}"
        );
        assert!(!out.contains("abc123XYZ"), "token= leaked: {out}");
        assert!(!out.contains("pair-9988"), "pairing_token= leaked: {out}");
        assert!(!out.contains("s3cr3t!"), "secret= leaked: {out}");
        assert!(!out.contains("privKey42"), "key= leaked: {out}");
        assert!(!out.contains("eyJhbGciOi"), "Bearer token leaked: {out}");
        assert!(
            !out.contains("json-tok-77"),
            "JSON pairing_token leaked: {out}"
        );
        assert!(!out.contains("k-999"), "JSON api_key leaked: {out}");

        // Must preserve diagnostic fidelity
        assert!(
            out.contains("2026-12-12T16:53:39.123456Z"),
            "Timestamp mangled: {out}"
        );
        assert!(
            out.contains("vela_win::vdd"),
            "Rust module path mangled: {out}"
        );
        assert!(
            out.contains("SudoMaker Virtual Display"),
            "VDD name mangled: {out}"
        );
        assert!(
            out.contains("2960x1848@120Hz"),
            "Landscape res mangled: {out}"
        );
        assert!(out.contains("1848x2960"), "Portrait res mangled: {out}");
        assert!(
            out.contains("code=-2 (0x80070057)"),
            "Win32 error code mangled: {out}"
        );
        assert!(
            out.contains("keyframe=true"),
            "keyframe=true falsely redacted: {out}"
        );
        assert!(
            out.contains("build=10.0.22631.4317"),
            "Windows build mangled: {out}"
        );
        assert!(out.contains("v0.6.2"), "Semver mangled: {out}");
        assert!(
            out.contains("[REDACTED_IPV4]:47890"),
            "Port after IPv4 lost: {out}"
        );
        assert!(
            out.contains("[[REDACTED_IPV6]]:47890"),
            "Port after IPv6 lost: {out}"
        );
    }

    #[test]
    fn rolling_log_writer_rotates_at_cap_and_redacts_in_flight() {
        let dir = temp_log_dir("rotate");
        let log_path = dir.join(ACTIVE_LOG_FILENAME);
        let prev_path = dir.join(PREV_LOG_FILENAME);

        // Use a small 1024-byte cap (minimum enforced by RollingLogState) to verify rotation.
        let writer = RollingLogWriter::with_paths(log_path.clone(), prev_path.clone(), 1024);

        for idx in 0..20 {
            let mut w = writer.make_writer();
            writeln!(
                w,
                "2026-12-12T16:53:39Z INFO line={idx:02} peer=192.168.50.{idx} token=secret_{idx:02} res=2960x1848 padding=0123456789abcdef0123456789"
            )
            .unwrap();
        }
        writer.flush();

        assert!(log_path.exists(), "active log must exist");
        assert!(prev_path.exists(), "rotated prev log must exist");
        let active_txt = fs::read_to_string(&log_path).unwrap();
        let prev_txt = fs::read_to_string(&prev_path).unwrap();
        assert!(
            active_txt.len() <= 1024,
            "active log exceeded cap: {} bytes",
            active_txt.len()
        );
        assert!(!active_txt.is_empty());
        assert!(!prev_txt.is_empty());
        assert!(active_txt.contains("line=19"));
        assert!(active_txt.contains("2960x1848"));
        assert!(!active_txt.contains("192.168.50."));
        assert!(!active_txt.contains("secret_"));
        assert!(!prev_txt.contains("192.168.50."));
        assert!(!prev_txt.contains("secret_"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_diagnostics_log_bundles_header_monitors_config_and_redacted_tail() {
        let dir = temp_log_dir("export");
        let log_path = dir.join(ACTIVE_LOG_FILENAME);
        let prev_path = dir.join(PREV_LOG_FILENAME);

        fs::write(
            &prev_path,
            "2026-12-12T16:50:00Z INFO prev_line lan=10.0.0.5 token=oldtok\n",
        )
        .unwrap();
        fs::write(
            &log_path,
            "2026-12-12T16:53:39Z WARN SetOrientation 1848x2960 code=-2 peer=192.168.1.99 secret=topsecret\n",
        )
        .unwrap();

        let monitors = vec![
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY1".to_string(),
                adapter_string: "NVIDIA GeForce RTX 4080".to_string(),
                is_primary: true,
                is_virtual: false,
                left: 0,
                top: 0,
                width: 3840,
                height: 2160,
                scale: 2,
                refresh_hz: 144,
            },
            MonitorDescriptor {
                device_name: r"\\.\DISPLAY2".to_string(),
                adapter_string: "SudoMaker Virtual Display".to_string(),
                is_primary: false,
                is_virtual: true,
                left: 3840,
                top: 0,
                width: 2960,
                height: 1848,
                scale: 2,
                refresh_hz: 120,
            },
        ];
        let cfg = HostConfig {
            auto_detach_virtual_display: true,
            prefer_virtual_display: true,
            ..HostConfig::default()
        };
        let extra = vec![(
            "Session Peer",
            "Tab S9 Ultra at 192.168.1.99 token=live123".to_string(),
        )];

        let out_path = export_diagnostics_log_to(
            &dir,
            &log_path,
            &prev_path,
            false,
            &monitors,
            VddDriverKind::SudoVda,
            &cfg,
            &extra,
            None,
        )
        .expect("diagnostics export should succeed");

        assert!(out_path.is_file());
        let fname = out_path.file_name().unwrap().to_string_lossy();
        assert!(fname.starts_with("vela-windows-diagnostics-"));
        assert!(fname.ends_with(".log"));

        let content = fs::read_to_string(&out_path).unwrap();
        assert!(content.contains("Vela Version:"));
        assert!(content.contains("Detected VDD Driver: SudoVda"));
        assert!(content.contains("auto_detach_virtual_display: true"));
        assert!(content.contains("prefer_virtual_display: true"));
        assert!(content.contains(r"\\.\DISPLAY1"));
        assert!(content.contains(r"\\.\DISPLAY2"));
        assert!(content.contains("2960x1848"));
        assert!(content.contains("SetOrientation 1848x2960 code=-2"));
        assert!(content.contains("prev_line"));
        assert!(!content.contains("10.0.0.5"));
        assert!(!content.contains("192.168.1.99"));
        assert!(!content.contains("oldtok"));
        assert!(!content.contains("topsecret"));
        assert!(!content.contains("live123"));

        let _ = fs::remove_dir_all(&dir);
    }
}
