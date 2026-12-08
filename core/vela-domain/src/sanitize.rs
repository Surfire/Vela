//! Cross-platform filename sanitizer (traversal, Windows reserved device names, control/bidi chars)
//! and bounded SHA-256 clipboard deduplication ring.

use std::collections::{HashSet, VecDeque};

use sha2::{Digest, Sha256};

const DEFAULT_FALLBACK_FILENAME: &str = "vela_file";
const MAX_FILENAME_BYTES: usize = 200;

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT0"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_forbidden_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

/// Sanitizes an untrusted peer-supplied filename into a safe single path component across macOS,
/// Windows, and Android:
/// - Strips directory prefixes & path traversal (`..`, `.`, `/`, `\`).
/// - Removes control chars, Unicode bidi overrides (RTLO spoofing), and OS-illegal chars.
/// - Neutralizes Windows reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
/// - Trims trailing spaces/dots and clamps UTF-8 byte length safely on char boundaries.
pub fn sanitize_filename(raw: &str) -> String {
    // Take only the last non-empty path component across both POSIX `/` and Windows `\` separators.
    let base = raw
        .split(['/', '\\'])
        .rfind(|seg| !seg.trim().is_empty())
        .unwrap_or("");

    let filtered: String = base.chars().filter(|&c| !is_forbidden_char(c)).collect();

    let mut clean = filtered
        .trim()
        .trim_end_matches(['.', ' '])
        .trim_start_matches('.')
        .trim()
        .to_string();

    if clean.is_empty() || clean == "." || clean == ".." {
        return DEFAULT_FALLBACK_FILENAME.to_string();
    }

    let stem = clean.split('.').next().unwrap_or(&clean);
    if is_windows_reserved_stem(stem) {
        clean.insert(0, '_');
    }

    if clean.len() > MAX_FILENAME_BYTES {
        // Preserve short extension when truncating long filenames on valid UTF-8 boundaries.
        let (stem_part, ext_part) = match clean.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && !e.is_empty() && e.len() <= 16 => (s, Some(e)),
            _ => (clean.as_str(), None),
        };
        let suffix_len = ext_part.map(|e| e.len() + 1).unwrap_or(0);
        let budget = MAX_FILENAME_BYTES.saturating_sub(suffix_len);
        let mut end = 0usize;
        for (idx, ch) in stem_part.char_indices() {
            let next = idx + ch.len_utf8();
            if next > budget {
                break;
            }
            end = next;
        }
        let mut truncated = stem_part[..end].trim_end_matches(['.', ' ']).to_string();
        if let Some(ext) = ext_part {
            if !truncated.is_empty() {
                truncated.push('.');
                truncated.push_str(ext);
            } else {
                truncated = format!("{DEFAULT_FALLBACK_FILENAME}.{ext}");
            }
        }
        clean = truncated;
    }

    if clean.is_empty() || clean == "." || clean == ".." {
        DEFAULT_FALLBACK_FILENAME.to_string()
    } else {
        clean
    }
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

pub fn sha256_hex(data: &[u8]) -> String {
    let digest = sha256_bytes(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Bounded FIFO SHA-256 deduplication ring preventing clipboard ping-pong echo loops.
#[derive(Debug, Clone)]
pub struct ClipboardDedupRing {
    capacity: usize,
    order: VecDeque<[u8; 32]>,
    seen: HashSet<[u8; 32]>,
}

impl ClipboardDedupRing {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            order: VecDeque::with_capacity(cap),
            seen: HashSet::with_capacity(cap),
        }
    }

    /// Checks whether `data` is unseen; if new, records its SHA-256 hash and returns `true`.
    /// Returns `false` if `data` is already in the ring (echo/duplicate).
    pub fn check_and_record(&mut self, data: &[u8]) -> bool {
        self.record_hash(sha256_bytes(data))
    }

    pub fn record_hash(&mut self, hash: [u8; 32]) -> bool {
        if self.seen.contains(&hash) {
            return false;
        }
        if self.order.len() >= self.capacity
            && let Some(oldest) = self.order.pop_front()
        {
            self.seen.remove(&oldest);
        }
        self.order.push_back(hash);
        self.seen.insert(hash);
        true
    }

    pub fn contains(&self, data: &[u8]) -> bool {
        self.seen.contains(&sha256_bytes(data))
    }

    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filename_sanitizer_blocks_traversal_reserved_names_and_bidi_spoofing() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename(r"C:\Users\bob\..\..\secret.txt"),
            "secret.txt"
        );
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_filename("COM1.log"), "_COM1.log");
        assert_eq!(sanitize_filename("lpt9"), "_lpt9");
        assert_eq!(sanitize_filename("report\u{202E}gpj.exe"), "reportgpj.exe");
        assert_eq!(sanitize_filename("  ...  "), "vela_file");
        assert_eq!(sanitize_filename("hello\x00world\n.pdf"), "helloworld.pdf");
        assert_eq!(sanitize_filename("设计稿 2026.png"), "设计稿 2026.png");

        let huge = format!("{}.webp", "中".repeat(120));
        let clipped = sanitize_filename(&huge);
        assert!(clipped.len() <= MAX_FILENAME_BYTES);
        assert!(clipped.ends_with(".webp"));
    }

    #[test]
    fn clipboard_dedup_ring_evicts_oldest_and_blocks_echoes() {
        let mut ring = ClipboardDedupRing::new(2);
        assert!(ring.check_and_record(b"alpha"));
        assert!(!ring.check_and_record(b"alpha"));
        assert!(ring.check_and_record(b"beta"));
        assert_eq!(ring.len(), 2);
        // Inserting gamma evicts alpha
        assert!(ring.check_and_record(b"gamma"));
        assert!(!ring.contains(b"alpha"));
        assert!(ring.contains(b"beta"));
        assert!(ring.contains(b"gamma"));
        assert!(ring.check_and_record(b"alpha"));
    }
}
