//! Serialized incoming file-transfer offer correlation, byte-size & SHA-256 verification,
//! and collision-safe atomic file commits (`name (1).ext`) into the active user's Downloads folder.

use super::HostPlatform;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::warn;
use vela_protocol::ControlMessage;
use vela_transport::{TransportError, VelaSession};

/// Maximum incoming file transfer size accepted automatically (512 MiB).
pub const MAX_INCOMING_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of concurrent accepted-but-uncompleted incoming file offers per session.
pub const MAX_PENDING_FILE_OFFERS: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingFileOffer {
    pub filename: String,
    pub size_bytes: u64,
    pub expected_sha256: String,
}

/// Thread-safe registry correlating accepted `FileOffer` metadata with incoming QUIC bi-streams.
#[derive(Clone, Default)]
pub struct PendingFileOfferRegistry {
    inner: Arc<Mutex<HashMap<u64, PendingFileOffer>>>,
}

impl PendingFileOfferRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an accepted offer unless the pending queue has reached [`MAX_PENDING_FILE_OFFERS`].
    pub fn register(&self, transfer_id: u64, offer: PendingFileOffer) -> bool {
        self.inner
            .lock()
            .map(|mut map| {
                if map.len() >= MAX_PENDING_FILE_OFFERS && !map.contains_key(&transfer_id) {
                    false
                } else {
                    map.insert(transfer_id, offer);
                    true
                }
            })
            .unwrap_or(false)
    }

    pub fn take(&self, transfer_id: u64) -> Option<PendingFileOffer> {
        self.inner
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&transfer_id))
    }

    pub fn remove(&self, transfer_id: u64) {
        if let Ok(mut map) = self.inner.lock() {
            map.remove(&transfer_id);
        }
    }

    /// Returns `true` only when `transfer_id` matches an explicitly accepted `FileOffer` and
    /// `size_bytes` does not exceed the declared offer size or [`MAX_INCOMING_FILE_BYTES`].
    ///
    /// Wired directly into `VelaSession::set_file_transfer_authorizer` so unauthorized or
    /// oversized `0x04` streams are rejected at the transport boundary before any disk I/O.
    pub fn is_authorized(&self, transfer_id: u64, size_bytes: u64) -> bool {
        if size_bytes > MAX_INCOMING_FILE_BYTES {
            return false;
        }
        self.inner
            .lock()
            .ok()
            .and_then(|map| {
                map.get(&transfer_id)
                    .map(|offer| size_bytes <= offer.size_bytes)
            })
            .unwrap_or(false)
    }
}

/// Sanitizes an incoming file offer filename via shared `vela_domain::sanitize_filename`,
/// rejecting empty, whitespace-only, or pure traversal (`..`/`.`) inputs with `None` and
/// neutralizing Windows reserved device names (`CON`, `NUL`, `COM1`..), control chars, and
/// Unicode RTLO bidi overrides.
pub fn sanitize_offer_filename(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let last_seg = trimmed
        .split(['/', '\\'])
        .rfind(|seg| !seg.trim().is_empty())
        .map(str::trim)?;
    if last_seg == "." || last_seg == ".." {
        return None;
    }
    let clean = vela_domain::sanitize_filename(trimmed);
    if clean.is_empty() { None } else { Some(clean) }
}

fn split_filename_stem_ext(name: &str) -> (&str, &str) {
    if let Some(dot) = name.rfind('.')
        && dot > 0
        && dot + 1 < name.len()
    {
        (&name[..dot], &name[dot..])
    } else {
        (name, "")
    }
}

/// Formats a collision-safe candidate filename (`report.pdf`, `report (1).pdf`, `README (2)`).
pub fn format_collision_safe_name(safe_name: &str, index: usize) -> String {
    if index == 0 {
        return safe_name.to_string();
    }
    let (stem, ext) = split_filename_stem_ext(safe_name);
    format!("{stem} ({index}){ext}")
}

/// Atomically moves `temp_path` into `dest_dir` under `safe_name` without ever overwriting an
/// existing file or traversing symlinks/NTFS junctions, falling back to `name (1).ext`,
/// `name (2).ext`, etc.
pub fn commit_received_file_unique(
    temp_path: &Path,
    dest_dir: &Path,
    safe_name: &str,
) -> std::io::Result<PathBuf> {
    let map_sec_err = |err: anyhow::Error| {
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, err.to_string())
    };
    crate::config::reject_if_reparse_point(temp_path).map_err(map_sec_err)?;
    crate::config::ensure_safe_directory_no_reparse(dest_dir).map_err(map_sec_err)?;
    for idx in 0..10_000usize {
        let candidate = dest_dir.join(format_collision_safe_name(safe_name, idx));
        crate::config::reject_if_reparse_point(&candidate).map_err(map_sec_err)?;
        match std::fs::hard_link(temp_path, &candidate) {
            Ok(()) => {
                let _ = std::fs::remove_file(temp_path);
                return Ok(candidate);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                crate::config::reject_dir_and_parent_reparse_points(dest_dir)
                    .map_err(map_sec_err)?;
                std::fs::rename(temp_path, &candidate)?;
                return Ok(candidate);
            }
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let (stem, ext) = split_filename_stem_ext(safe_name);
    let fallback = dest_dir.join(format!("{stem} ({ts}){ext}"));
    crate::config::reject_if_reparse_point(&fallback).map_err(map_sec_err)?;
    match std::fs::symlink_metadata(&fallback) {
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "fallback destination already exists",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::rename(temp_path, &fallback)?;
    Ok(fallback)
}

/// Spawns the single serialized incoming QUIC bi-stream file acceptor for one `VelaSession`.
pub(crate) fn spawn_file_accept_task(
    session: Arc<VelaSession>,
    platform: Arc<dyn HostPlatform>,
    offers: PendingFileOfferRegistry,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let dest_dir = platform.downloads_dir();
            if let Err(err) = crate::config::ensure_safe_directory_no_reparse(&dest_dir) {
                warn!(
                    "refusing incoming file transfer into unsafe downloads dir {}: {err:#}",
                    dest_dir.display()
                );
                if session.is_closed() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                continue;
            }
            match session.accept_file_stream(&dest_dir).await {
                Ok((rx_id, temp_path, received, actual_sha)) => {
                    let Some(offer) = offers.take(rx_id) else {
                        let _ = std::fs::remove_file(&temp_path);
                        let _ = session
                            .send_control(&ControlMessage::FileProgress {
                                transfer_id: rx_id,
                                bytes_done: received,
                                total_bytes: received,
                                done: false,
                                error: "unrecognized or unaccepted file transfer_id".into(),
                            })
                            .await;
                        continue;
                    };

                    let final_err = if received > MAX_INCOMING_FILE_BYTES {
                        let _ = std::fs::remove_file(&temp_path);
                        "received file exceeds 512 MiB safety limit".to_string()
                    } else if received != offer.size_bytes {
                        let _ = std::fs::remove_file(&temp_path);
                        format!(
                            "file size mismatch: expected {} bytes, received {received}",
                            offer.size_bytes
                        )
                    } else if !offer.expected_sha256.is_empty()
                        && !actual_sha.eq_ignore_ascii_case(&offer.expected_sha256)
                    {
                        let _ = std::fs::remove_file(&temp_path);
                        format!(
                            "SHA-256 mismatch: expected {}, got {actual_sha}",
                            offer.expected_sha256
                        )
                    } else {
                        let dest_dir_commit = dest_dir.clone();
                        let filename_commit = offer.filename.clone();
                        let temp_commit = temp_path.clone();
                        match tokio::task::spawn_blocking(move || {
                            commit_received_file_unique(
                                &temp_commit,
                                &dest_dir_commit,
                                &filename_commit,
                            )
                        })
                        .await
                        {
                            Ok(Ok(_saved_path)) => String::new(),
                            Ok(Err(e)) => {
                                let _ = std::fs::remove_file(&temp_path);
                                format!("failed to save file: {e}")
                            }
                            Err(e) => {
                                let _ = std::fs::remove_file(&temp_path);
                                format!("file save task failed: {e}")
                            }
                        }
                    };

                    let _ = session
                        .send_control(&ControlMessage::FileProgress {
                            transfer_id: rx_id,
                            bytes_done: received,
                            total_bytes: offer.size_bytes,
                            done: final_err.is_empty(),
                            error: final_err,
                        })
                        .await;
                }
                Err(TransportError::FileTransfer(reason)) => {
                    warn!("rejected incoming file stream at transport boundary: {reason}");
                    if session.is_closed() {
                        break;
                    }
                    continue;
                }
                Err(_) => break,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_offer_filename_blocks_traversal() {
        assert_eq!(
            sanitize_offer_filename("../../evil/report.pdf"),
            Some("report.pdf".to_string())
        );
        assert_eq!(
            sanitize_offer_filename("C:\\Users\\demo\\photo:1.png"),
            Some("photo1.png".to_string())
        );
        assert_eq!(sanitize_offer_filename("CON"), Some("_CON".to_string()));
        assert_eq!(
            sanitize_offer_filename("nul.txt"),
            Some("_nul.txt".to_string())
        );
        assert_eq!(
            sanitize_offer_filename("report\u{202E}gpj.exe"),
            Some("reportgpj.exe".to_string())
        );
        assert_eq!(sanitize_offer_filename(".."), None);
        assert_eq!(sanitize_offer_filename("   "), None);

        let reg = PendingFileOfferRegistry::new();
        assert!(!reg.is_authorized(42, 100));
        assert!(reg.register(
            42,
            PendingFileOffer {
                filename: "report.pdf".into(),
                size_bytes: 1024,
                expected_sha256: String::new(),
            }
        ));
        assert!(reg.is_authorized(42, 1024));
        assert!(reg.is_authorized(42, 512));
        assert!(!reg.is_authorized(42, 1025));
        assert!(!reg.is_authorized(43, 10));
    }

    #[test]
    fn collision_safe_file_commit_numbers_duplicates_without_overwriting() {
        assert_eq!(format_collision_safe_name("report.pdf", 0), "report.pdf");
        assert_eq!(
            format_collision_safe_name("report.pdf", 1),
            "report (1).pdf"
        );
        assert_eq!(format_collision_safe_name("README", 2), "README (2)");
        assert_eq!(
            format_collision_safe_name("archive.tar.gz", 1),
            "archive.tar (1).gz"
        );

        let dir =
            std::env::temp_dir().join(format!("vela-session-unique-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let tmp1 = dir.join("tmp1.part");
        std::fs::write(&tmp1, b"first").unwrap();
        let saved1 = commit_received_file_unique(&tmp1, &dir, "report.pdf").unwrap();
        assert_eq!(saved1.file_name().unwrap(), "report.pdf");

        let tmp2 = dir.join("tmp2.part");
        std::fs::write(&tmp2, b"second").unwrap();
        let saved2 = commit_received_file_unique(&tmp2, &dir, "report.pdf").unwrap();
        assert_eq!(saved2.file_name().unwrap(), "report (1).pdf");

        assert_eq!(std::fs::read(&saved1).unwrap(), b"first");
        assert_eq!(std::fs::read(&saved2).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn commit_received_file_rejects_symlink_dest_dir_and_candidate_symlink() {
        use std::os::unix::fs::symlink;

        let base = std::env::temp_dir().join(format!(
            "vela-session-file-symlink-guard-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let victim = outside.join("victim.txt");
        std::fs::write(&victim, b"safe").unwrap();

        let tmp = base.join("incoming.part");
        std::fs::write(&tmp, b"payload").unwrap();

        // 1. Symlinked Downloads\Vela directory MUST be rejected.
        let link_dest = base.join("Downloads-link");
        symlink(&outside, &link_dest).unwrap();
        let err = commit_received_file_unique(&tmp, &link_dest, "report.pdf").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

        // 2. Symlinked parent Downloads directory (targeting Downloads\Vela) MUST be rejected.
        let err2 =
            commit_received_file_unique(&tmp, &link_dest.join("Vela"), "report.pdf").unwrap_err();
        assert_eq!(err2.kind(), std::io::ErrorKind::PermissionDenied);

        // 3. Pre-planted candidate symlink inside regular dest_dir MUST be rejected.
        let real_dest = base.join("real-downloads");
        std::fs::create_dir_all(&real_dest).unwrap();
        symlink(&victim, real_dest.join("report.pdf")).unwrap();
        let err3 = commit_received_file_unique(&tmp, &real_dest, "report.pdf").unwrap_err();
        assert_eq!(err3.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&victim).unwrap(), b"safe");

        let _ = std::fs::remove_dir_all(&base);
    }
}
