//! Serialized incoming file-transfer offer correlation, byte-size & SHA-256 verification,
//! and collision-safe atomic file commits (`name (1).ext`) into the active user's Downloads folder.

use super::HostPlatform;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::warn;
use vela_protocol::ControlMessage;
use vela_transport::{HostAuthManager, TransportError, VelaSession, tls::FileUploadPermit};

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

struct AcceptedOffer {
    file: PendingFileOffer,
    permit: Option<FileUploadPermit>,
}

impl AcceptedOffer {
    fn valid(&self) -> bool {
        self.permit.as_ref().is_none_or(FileUploadPermit::is_valid)
    }
}

/// Thread-safe registry correlating accepted `FileOffer` metadata with incoming QUIC bi-streams.
#[derive(Clone, Default)]
pub struct PendingFileOfferRegistry {
    inner: Arc<Mutex<HashMap<u64, AcceptedOffer>>>,
    peer: Option<(Arc<HostAuthManager>, String)>,
}

impl PendingFileOfferRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_host_peer(auth: Option<Arc<HostAuthManager>>, id: Option<&str>) -> Self {
        Self {
            peer: auth.zip(id.map(str::to_owned)),
            ..Self::default()
        }
    }

    /// Never replace an accepted offer, even when two files share a name or the peer reuses an ID.
    pub fn register(&self, transfer_id: u64, offer: PendingFileOffer) -> bool {
        let permit = if let Some((auth, peer)) = &self.peer {
            let Some(grant) = auth.file_upload_permit(peer) else {
                return false;
            };
            Some(grant)
        } else {
            None
        };
        self.inner
            .lock()
            .map(|mut map| {
                map.retain(|_, entry| entry.valid());
                if map.len() >= MAX_PENDING_FILE_OFFERS || map.contains_key(&transfer_id) {
                    false
                } else {
                    map.insert(
                        transfer_id,
                        AcceptedOffer {
                            file: offer,
                            permit,
                        },
                    );
                    true
                }
            })
            .unwrap_or(false)
    }

    pub fn response_for_offer(
        &self,
        transfer_id: u64,
        offer: PendingFileOffer,
        directory: &Path,
    ) -> ControlMessage {
        let reason = if crate::config::ensure_safe_directory_no_reparse(directory).is_err() {
            "download directory unavailable"
        } else if !self.register(transfer_id, offer) {
            "duplicate or too many pending file transfers"
        } else {
            ""
        };
        ControlMessage::FileResponse {
            transfer_id,
            accepted: reason.is_empty(),
            reason: reason.into(),
        }
    }

    fn take(&self, transfer_id: u64) -> Option<AcceptedOffer> {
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
                    .map(|entry| entry.valid() && size_bytes <= entry.file.size_bytes)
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

/// Validates a received temporary file against its registered [`PendingFileOffer`], commits it
/// atomically into `dest_dir` on success (or removes the temporary file on any rejection), and
/// returns `(terminal FileProgress, committed PathBuf if saved)`.
pub fn finalize_received_file_with_path(
    transfer_id: u64,
    temp_path: &Path,
    received: u64,
    actual_sha: &str,
    dest_dir: &Path,
    offers: &PendingFileOfferRegistry,
) -> (ControlMessage, Option<PathBuf>, String) {
    let Some(accepted) = offers.take(transfer_id) else {
        let _ = std::fs::remove_file(temp_path);
        return (
            ControlMessage::FileProgress {
                transfer_id,
                bytes_done: received,
                total_bytes: received,
                done: true,
                error: "unrecognized or unaccepted file transfer_id".into(),
            },
            None,
            String::new(),
        );
    };

    let offer = &accepted.file;
    let mut saved_path = None;
    let final_err = if received > MAX_INCOMING_FILE_BYTES {
        let _ = std::fs::remove_file(temp_path);
        "received file exceeds 512 MiB safety limit".to_string()
    } else if received != offer.size_bytes {
        let _ = std::fs::remove_file(temp_path);
        format!(
            "file size mismatch: expected {} bytes, received {received}",
            offer.size_bytes
        )
    } else if !offer.expected_sha256.is_empty()
        && !actual_sha.eq_ignore_ascii_case(&offer.expected_sha256)
    {
        let _ = std::fs::remove_file(temp_path);
        format!(
            "SHA-256 mismatch: expected {}, got {actual_sha}",
            offer.expected_sha256
        )
    } else if !accepted.valid() {
        let _ = std::fs::remove_file(temp_path);
        "file transfer permission revoked".to_string()
    } else {
        match commit_received_file_unique(temp_path, dest_dir, &offer.filename) {
            Ok(path) => {
                saved_path = Some(path);
                String::new()
            }
            Err(e) => {
                let _ = std::fs::remove_file(temp_path);
                format!("failed to save file: {e}")
            }
        }
    };

    (
        ControlMessage::FileProgress {
            transfer_id,
            bytes_done: received,
            total_bytes: offer.size_bytes,
            done: true,
            error: final_err,
        },
        saved_path,
        accepted.file.filename,
    )
}

/// Validates a received temporary file against its registered [`PendingFileOffer`], commits it
/// atomically into `dest_dir` on success (or removes the temporary file on any rejection), and
/// returns the terminal [`ControlMessage::FileProgress`] packet (`done: true` on BOTH success and
/// terminal error so cross-platform senders always clear `outgoingFiles` cleanly).
pub fn finalize_received_file_progress(
    transfer_id: u64,
    temp_path: &Path,
    received: u64,
    actual_sha: &str,
    dest_dir: &Path,
    offers: &PendingFileOfferRegistry,
) -> ControlMessage {
    finalize_received_file_with_path(
        transfer_id,
        temp_path,
        received,
        actual_sha,
        dest_dir,
        offers,
    )
    .0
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
                    let dest_dir_commit = dest_dir.clone();
                    let offers_commit = offers.clone();
                    let temp_commit = temp_path.clone();
                    let progress = match tokio::task::spawn_blocking(move || {
                        finalize_received_file_progress(
                            rx_id,
                            &temp_commit,
                            received,
                            &actual_sha,
                            &dest_dir_commit,
                            &offers_commit,
                        )
                    })
                    .await
                    {
                        Ok(msg) => msg,
                        Err(e) => {
                            let _ = std::fs::remove_file(&temp_path);
                            ControlMessage::FileProgress {
                                transfer_id: rx_id,
                                bytes_done: received,
                                total_bytes: received,
                                done: true,
                                error: format!("file save task failed: {e}"),
                            }
                        }
                    };

                    let _ = session.send_control(&progress).await;
                }
                Err(reason @ (TransportError::Io(_) | TransportError::FileTransfer(_))) => {
                    // Both are per-stream failures. accept_bi connection errors exit below.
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

    #[test]
    fn terminal_file_progress_error_responses_always_set_done_true() {
        let base = std::env::temp_dir().join(format!(
            "vela-session-file-progress-err-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let offers = PendingFileOfferRegistry::new();

        // 1. Unrecognized transfer_id MUST emit done=true with non-empty error and delete temp file.
        let tmp_unknown = base.join("unknown.part");
        std::fs::write(&tmp_unknown, b"abc").unwrap();
        let msg_unknown =
            finalize_received_file_progress(999, &tmp_unknown, 3, "deadbeef", &base, &offers);
        match msg_unknown {
            ControlMessage::FileProgress {
                transfer_id,
                done,
                error,
                ..
            } => {
                assert_eq!(transfer_id, 999);
                assert!(done, "terminal unrecognized-offer error must set done=true");
                assert!(!error.is_empty());
            }
            other => panic!("expected FileProgress, got {other:?}"),
        }
        assert!(!tmp_unknown.exists());

        // 2. Size mismatch MUST emit done=true with non-empty error.
        assert!(offers.register(
            10,
            PendingFileOffer {
                filename: "mismatch.bin".into(),
                size_bytes: 16,
                expected_sha256: String::new(),
            }
        ));
        let tmp_size = base.join("size.part");
        std::fs::write(&tmp_size, b"short").unwrap();
        let msg_size = finalize_received_file_progress(10, &tmp_size, 5, "", &base, &offers);
        match msg_size {
            ControlMessage::FileProgress {
                transfer_id,
                done,
                error,
                ..
            } => {
                assert_eq!(transfer_id, 10);
                assert!(done, "terminal size-mismatch error must set done=true");
                assert!(error.contains("size mismatch"), "got error: {error}");
            }
            other => panic!("expected FileProgress, got {other:?}"),
        }
        assert!(!tmp_size.exists());

        // 3. SHA-256 mismatch MUST emit done=true with non-empty error.
        assert!(offers.register(
            11,
            PendingFileOffer {
                filename: "badsha.bin".into(),
                size_bytes: 4,
                expected_sha256: "aa".repeat(32),
            }
        ));
        let tmp_sha = base.join("sha.part");
        std::fs::write(&tmp_sha, b"1234").unwrap();
        let msg_sha =
            finalize_received_file_progress(11, &tmp_sha, 4, &"bb".repeat(32), &base, &offers);
        match msg_sha {
            ControlMessage::FileProgress {
                transfer_id,
                done,
                error,
                ..
            } => {
                assert_eq!(transfer_id, 11);
                assert!(done, "terminal SHA-256 mismatch error must set done=true");
                assert!(error.contains("SHA-256 mismatch"), "got error: {error}");
            }
            other => panic!("expected FileProgress, got {other:?}"),
        }
        assert!(!tmp_sha.exists());

        // 4. Commit failure (missing temp file) MUST emit done=true with non-empty error.
        assert!(offers.register(
            12,
            PendingFileOffer {
                filename: "missing.bin".into(),
                size_bytes: 4,
                expected_sha256: String::new(),
            }
        ));
        let tmp_missing = base.join("does-not-exist.part");
        let msg_commit = finalize_received_file_progress(12, &tmp_missing, 4, "", &base, &offers);
        match msg_commit {
            ControlMessage::FileProgress {
                transfer_id,
                done,
                error,
                ..
            } => {
                assert_eq!(transfer_id, 12);
                assert!(done, "terminal commit error must set done=true");
                assert!(error.contains("failed to save file"), "got error: {error}");
            }
            other => panic!("expected FileProgress, got {other:?}"),
        }

        // 5. Valid file commits cleanly and emits done=true with empty error.
        let body = b"ok-bytes";
        let sha = vela_domain::sha256_hex(body);
        assert!(offers.register(
            13,
            PendingFileOffer {
                filename: "good.txt".into(),
                size_bytes: body.len() as u64,
                expected_sha256: sha.clone(),
            }
        ));
        let tmp_ok = base.join("ok.part");
        std::fs::write(&tmp_ok, body).unwrap();
        let msg_ok =
            finalize_received_file_progress(13, &tmp_ok, body.len() as u64, &sha, &base, &offers);
        match msg_ok {
            ControlMessage::FileProgress {
                transfer_id,
                done,
                error,
                bytes_done,
                total_bytes,
            } => {
                assert_eq!(transfer_id, 13);
                assert!(done);
                assert!(error.is_empty());
                assert_eq!(bytes_done, body.len() as u64);
                assert_eq!(total_bytes, body.len() as u64);
            }
            other => panic!("expected FileProgress, got {other:?}"),
        }
        assert_eq!(std::fs::read(base.join("good.txt")).unwrap(), body);

        let _ = std::fs::remove_dir_all(&base);
    }
}
