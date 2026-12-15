//! Persistent JSON store for saved remote Vela hosts (`%LOCALAPPDATA%\Vela\saved-hosts.json`)
//! and canonical Pairing QR JSON import for the Windows Desktop Viewer.
//!
//! Mirrors macOS `VelaSavedHostsStore` and Android `VelaHostStore`: deduplicates by TLS
//! fingerprint, P2P endpoint ID, or primary `ip:port`, defaults PC-to-PC sessions to `"primary"`
//! (host's physical main screen), and writes atomically via temp file + rename.

use crate::viewer::display_planner::ViewerDisplayMode;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use vela_domain::pairing::PairingPayload;

/// Persisted remote Vela host entry for Windows Desktop Viewer one-click reconnection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedHost {
    pub id: String,
    pub name: String,
    #[serde(default = "default_host_os")]
    pub host_os: String,
    #[serde(default)]
    pub lan_ip: String,
    #[serde(default)]
    pub tailscale_ip: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub p2p_endpoint_id: String,
    #[serde(default)]
    pub pairing_token: String,
    #[serde(default)]
    pub display_mode: ViewerDisplayMode,
    #[serde(default)]
    pub preferred_refresh_hz: u16,
    #[serde(default = "default_true")]
    pub audio_enabled: bool,
    #[serde(default)]
    pub preferred_display_target: Option<String>,
    #[serde(default)]
    pub last_connected_at: u64,
}

fn default_host_os() -> String {
    "unknown".to_string()
}

fn default_port() -> u16 {
    47890
}

fn default_true() -> bool {
    true
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Generates a lightweight unique ID without pulling in an external `uuid` crate.
pub fn generate_host_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("host-{nanos:x}-{seq:x}")
}

impl SavedHost {
    /// Returns `true` iff `raw` is a canonical 64-hex SHA-256 TLS certificate fingerprint
    /// (excluding `"p2p:<64-hex>"` and colon-stripped 67-char `"p2p<64-hex>"` peer IDs).
    pub fn is_valid_tls_fingerprint_hex(raw: &str) -> bool {
        let clean: String = raw
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect();
        clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit())
    }

    /// Extracts the 64-hex `iroh` EndpointId if `raw` is `"p2p:<64-hex>"` or a legacy 67-char
    /// colon-stripped `"p2p<64-hex>"` string (Issue #19).
    pub fn extract_p2p_endpoint_id_from_peer_id(raw: &str) -> Option<String> {
        let lower = raw.trim().to_ascii_lowercase();
        let suffix = lower
            .strip_prefix("p2p:")
            .or_else(|| lower.strip_prefix("p2p"))?;
        let clean: String = suffix
            .chars()
            .filter(|c| !c.is_whitespace() && *c != ':')
            .collect();
        (clean.len() == 64 && clean.bytes().all(|b| b.is_ascii_hexdigit())).then_some(clean)
    }

    pub fn normalize(&mut self) {
        self.name = self.name.trim().to_string();
        if self.name.is_empty() {
            if !self.lan_ip.trim().is_empty() {
                self.name = self.lan_ip.trim().to_string();
            } else if !self.tailscale_ip.trim().is_empty() {
                self.name = self.tailscale_ip.trim().to_string();
            } else {
                self.name = "Remote PC".to_string();
            }
        }
        self.host_os = {
            let norm = self.host_os.trim().to_ascii_lowercase();
            if norm.is_empty() {
                "unknown".to_string()
            } else {
                norm
            }
        };
        self.lan_ip = self.lan_ip.trim().to_string();
        self.tailscale_ip = self.tailscale_ip.trim().to_string();
        if self.port == 0 {
            self.port = 47890;
        }
        self.p2p_endpoint_id = self.p2p_endpoint_id.trim().to_string();
        if let Some(recovered_p2p) = Self::extract_p2p_endpoint_id_from_peer_id(&self.fingerprint) {
            if self.p2p_endpoint_id.is_empty() {
                self.p2p_endpoint_id = recovered_p2p;
            }
            self.fingerprint.clear();
        } else {
            self.fingerprint = self
                .fingerprint
                .chars()
                .filter(|c| !c.is_whitespace() && *c != ':')
                .collect::<String>()
                .to_ascii_lowercase();
        }
        self.pairing_token = self.pairing_token.trim().to_string();
        self.preferred_display_target = self
            .preferred_display_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        if self.id.trim().is_empty() {
            self.id = generate_host_id();
        }
    }

    /// PC-to-PC Desktop Viewer defaults to `"primary"` (direct control of host's physical main
    /// monitor) until the user explicitly switches to `"virtual"` or `"physical:<id>"`.
    pub fn resolved_display_target(&self) -> &str {
        self.preferred_display_target
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("primary")
    }

    /// Returns deduplicated `SocketAddr` candidates (`lan_ip:port`, `tailscale_ip:port`).
    pub fn candidate_socket_addrs(&self) -> Vec<std::net::SocketAddr> {
        let mut out = Vec::new();
        for raw in [&self.lan_ip, &self.tailscale_ip] {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let addr_str = if trimmed.starts_with('[')
                || (trimmed.contains(':') && trimmed.matches(':').count() == 1)
            {
                trimmed.to_string()
            } else if trimmed.contains(':') {
                format!("[{trimmed}]:{}", self.port)
            } else {
                format!("{trimmed}:{}", self.port)
            };
            if let Ok(sock) = addr_str.parse::<std::net::SocketAddr>()
                && !out.contains(&sock)
            {
                out.push(sock);
            }
        }
        out
    }

    /// Builds a comma-separated `"ip:port"` display/connection string.
    pub fn candidates_csv(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for raw in [&self.lan_ip, &self.tailscale_ip] {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry = if trimmed.contains(':') {
                trimmed.to_string()
            } else {
                format!("{trimmed}:{}", self.port)
            };
            if !parts.contains(&entry) {
                parts.push(entry);
            }
        }
        (!parts.is_empty()).then(|| parts.join(","))
    }

    /// Concise subtitle shown in the Remote Viewer hub card (`192.168.1.62:47890 · P2P · abcd1234`).
    pub fn subtitle(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.lan_ip.is_empty() {
            parts.push(format!("{}:{}", self.lan_ip, self.port));
        } else if !self.tailscale_ip.is_empty() {
            parts.push(format!("{}:{}", self.tailscale_ip, self.port));
        }
        if !self.p2p_endpoint_id.is_empty() {
            parts.push("P2P".to_string());
        }
        if !self.fingerprint.is_empty() {
            let short: String = self.fingerprint.chars().take(8).collect();
            parts.push(short);
        }
        if parts.is_empty() {
            "未配置地址".to_string()
        } else {
            parts.join(" · ")
        }
    }

    /// Parses a manual address string (e.g. `"192.168.1.62:47890"` or `"192.168.1.62, 100.95.127.57:47890"`).
    #[allow(clippy::too_many_arguments)]
    pub fn from_manual_form(
        id: Option<String>,
        name: &str,
        address_csv: &str,
        pairing_token: &str,
        p2p_endpoint_id: &str,
        fingerprint: &str,
        display_mode: ViewerDisplayMode,
        preferred_refresh_hz: u16,
        audio_enabled: bool,
    ) -> Self {
        let mut lan_ip = String::new();
        let mut ts_ip = String::new();
        let mut port = 47890u16;
        let mut saw_port = false;

        for raw_part in address_csv.split(',') {
            let part = raw_part.trim();
            if part.is_empty() {
                continue;
            }
            let (host, p) = split_host_port(part);
            if !saw_port && p != 0 {
                port = p;
                saw_port = true;
            }
            if host.is_empty() {
                continue;
            }
            if host.starts_with("100.") && ts_ip.is_empty() {
                ts_ip = host;
            } else if lan_ip.is_empty() {
                lan_ip = host;
            } else if ts_ip.is_empty() {
                ts_ip = host;
            }
        }

        let mut host = Self {
            id: id.unwrap_or_else(generate_host_id),
            name: name.trim().to_string(),
            host_os: "unknown".to_string(),
            lan_ip,
            tailscale_ip: ts_ip,
            port,
            fingerprint: fingerprint.to_string(),
            p2p_endpoint_id: p2p_endpoint_id.to_string(),
            pairing_token: pairing_token.to_string(),
            display_mode,
            preferred_refresh_hz,
            audio_enabled,
            preferred_display_target: None,
            last_connected_at: now_unix_secs(),
        };
        host.normalize();
        host
    }

    /// Imports a canonical Vela Pairing QR JSON payload (both `{name, lan, ts, ...}` and `{host, ips, ...}`).
    pub fn from_pairing_json(raw: &str) -> Result<Self> {
        let payload = PairingPayload::from_json(raw)
            .map_err(|e| anyhow::anyhow!("invalid Vela pairing JSON: {e}"))?;
        let mut lan_ip = String::new();
        let mut ts_ip = String::new();
        for ip in &payload.ips {
            let trimmed = ip.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.starts_with("100.") && ts_ip.is_empty() {
                ts_ip = trimmed.to_string();
            } else if lan_ip.is_empty() {
                lan_ip = trimmed.to_string();
            } else if ts_ip.is_empty() {
                ts_ip = trimmed.to_string();
            }
        }
        let mut host = Self {
            id: generate_host_id(),
            name: payload.host,
            host_os: payload.os.unwrap_or_else(|| "unknown".to_string()),
            lan_ip,
            tailscale_ip: ts_ip,
            port: payload.port,
            fingerprint: payload.fp,
            p2p_endpoint_id: payload.p2p.unwrap_or_default(),
            pairing_token: payload.pairing_token.unwrap_or_default(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 0,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: now_unix_secs(),
        };
        host.normalize();
        Ok(host)
    }
}

fn split_host_port(raw: &str) -> (String, u16) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[')
        && let Some((ipv6, tail)) = rest.split_once(']')
    {
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.trim().parse::<u16>().ok())
            .unwrap_or(47890);
        return (ipv6.trim().to_string(), port);
    }
    if let Some((host, p)) = trimmed.rsplit_once(':')
        && !host.contains(':')
        && let Ok(parsed_port) = p.trim().parse::<u16>()
    {
        return (host.trim().to_string(), parsed_port);
    }
    (trimmed.to_string(), 47890)
}

#[derive(Serialize, Deserialize)]
struct SavedHostsEnvelope {
    version: u32,
    hosts: Vec<SavedHost>,
}

/// Thread-safe persistent store for saved remote Vela hosts.
pub struct SavedHostsStore {
    file_path: PathBuf,
    hosts: Mutex<Vec<SavedHost>>,
}

impl SavedHostsStore {
    pub fn default_file_path() -> PathBuf {
        crate::config::app_data_dir().join("saved-hosts.json")
    }

    pub fn load_default() -> Self {
        Self::open(Self::default_file_path())
    }

    pub fn open(file_path: PathBuf) -> Self {
        let hosts = load_from_disk(&file_path);
        Self {
            file_path,
            hosts: Mutex::new(hosts),
        }
    }

    /// Lists all saved hosts sorted by most recently connected first.
    pub fn list(&self) -> Vec<SavedHost> {
        let mut items = self.hosts.lock().unwrap_or_else(|e| e.into_inner()).clone();
        items.sort_by_key(|h| std::cmp::Reverse(h.last_connected_at));
        items
    }

    pub fn get(&self, id: &str) -> Option<SavedHost> {
        self.hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|h| h.id == id)
            .cloned()
    }

    pub fn find(&self, fingerprint: &str, p2p_endpoint_id: &str) -> Option<SavedHost> {
        let norm_fp = fingerprint.trim().to_ascii_lowercase();
        let norm_p2p = p2p_endpoint_id.trim();
        self.hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|existing| {
                (!norm_fp.is_empty()
                    && !existing.fingerprint.is_empty()
                    && existing.fingerprint == norm_fp)
                    || (!norm_p2p.is_empty()
                        && !existing.p2p_endpoint_id.is_empty()
                        && existing.p2p_endpoint_id == norm_p2p)
            })
            .cloned()
    }

    /// Inserts or merges a host entry and persists atomically.
    pub fn upsert(&self, mut incoming: SavedHost) -> SavedHost {
        incoming.normalize();
        let mut guard = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let match_idx = guard.iter().position(|existing| {
            if existing.id == incoming.id {
                return true;
            }
            if !incoming.fingerprint.is_empty()
                && !existing.fingerprint.is_empty()
                && existing.fingerprint == incoming.fingerprint
            {
                return true;
            }
            if !incoming.p2p_endpoint_id.is_empty()
                && !existing.p2p_endpoint_id.is_empty()
                && existing.p2p_endpoint_id == incoming.p2p_endpoint_id
            {
                return true;
            }
            if incoming.fingerprint.is_empty()
                && existing.fingerprint.is_empty()
                && !incoming.lan_ip.is_empty()
                && existing.lan_ip == incoming.lan_ip
                && existing.port == incoming.port
            {
                return true;
            }
            false
        });

        let saved = if let Some(idx) = match_idx {
            let prev = &guard[idx];
            let mut merged = SavedHost {
                id: prev.id.clone(),
                name: if incoming.name.trim().is_empty() {
                    prev.name.clone()
                } else {
                    incoming.name.clone()
                },
                host_os: if incoming.host_os == "unknown" {
                    prev.host_os.clone()
                } else {
                    incoming.host_os.clone()
                },
                lan_ip: if incoming.lan_ip.is_empty() {
                    prev.lan_ip.clone()
                } else {
                    incoming.lan_ip.clone()
                },
                tailscale_ip: if incoming.tailscale_ip.is_empty() {
                    prev.tailscale_ip.clone()
                } else {
                    incoming.tailscale_ip.clone()
                },
                port: if incoming.port == 0 {
                    prev.port
                } else {
                    incoming.port
                },
                fingerprint: if incoming.fingerprint.is_empty() {
                    prev.fingerprint.clone()
                } else {
                    incoming.fingerprint.clone()
                },
                p2p_endpoint_id: if incoming.p2p_endpoint_id.is_empty() {
                    prev.p2p_endpoint_id.clone()
                } else {
                    incoming.p2p_endpoint_id.clone()
                },
                pairing_token: if incoming.pairing_token.is_empty() {
                    prev.pairing_token.clone()
                } else {
                    incoming.pairing_token.clone()
                },
                display_mode: incoming.display_mode,
                preferred_refresh_hz: incoming.preferred_refresh_hz,
                audio_enabled: incoming.audio_enabled,
                preferred_display_target: incoming
                    .preferred_display_target
                    .clone()
                    .or_else(|| prev.preferred_display_target.clone()),
                last_connected_at: prev.last_connected_at.max(incoming.last_connected_at),
            };
            merged.normalize();
            guard[idx] = merged.clone();
            merged
        } else {
            guard.push(incoming.clone());
            incoming
        };

        let _ = persist_to_disk(&self.file_path, &guard);
        saved
    }

    pub fn rename(&self, id: &str, new_name: &str) -> bool {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut guard = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.iter_mut().find(|h| h.id == id) else {
            return false;
        };
        entry.name = trimmed.to_string();
        let _ = persist_to_disk(&self.file_path, &guard);
        true
    }

    pub fn update_preferences(
        &self,
        id: &str,
        display_mode: Option<ViewerDisplayMode>,
        preferred_refresh_hz: Option<u16>,
        audio_enabled: Option<bool>,
        preferred_display_target: Option<&str>,
    ) -> bool {
        let mut guard = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.iter_mut().find(|h| h.id == id) else {
            return false;
        };
        if let Some(m) = display_mode {
            entry.display_mode = m;
        }
        if let Some(hz) = preferred_refresh_hz {
            entry.preferred_refresh_hz = hz;
        }
        if let Some(a) = audio_enabled {
            entry.audio_enabled = a;
        }
        if let Some(t) = preferred_display_target
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            entry.preferred_display_target = Some(t.to_string());
        }
        let _ = persist_to_disk(&self.file_path, &guard);
        true
    }

    pub fn delete(&self, id: &str) -> bool {
        let mut guard = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        let before = guard.len();
        guard.retain(|h| h.id != id);
        if guard.len() == before {
            return false;
        }
        let _ = persist_to_disk(&self.file_path, &guard);
        true
    }
}

fn load_from_disk(path: &Path) -> Vec<SavedHost> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut hosts = if let Ok(env) = serde_json::from_str::<SavedHostsEnvelope>(&raw) {
        env.hosts
    } else {
        serde_json::from_str::<Vec<SavedHost>>(&raw).unwrap_or_default()
    };
    for h in &mut hosts {
        h.normalize();
    }
    hosts
}

fn persist_to_disk(path: &Path, hosts: &[SavedHost]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("failed to create saved-hosts directory")?;
    }
    let env = SavedHostsEnvelope {
        version: 1,
        hosts: hosts.to_vec(),
    };
    let json = serde_json::to_string_pretty(&env)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes())?;
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_live_pairing_json_and_deduplicates_in_store() {
        let dir = std::env::temp_dir().join(format!(
            "vela-saved-hosts-test-{}",
            now_unix_secs().wrapping_add(std::process::id() as u64)
        ));
        let _ = std::fs::create_dir_all(&dir);
        let store = SavedHostsStore::open(dir.join("saved-hosts.json"));

        let fp = "ab".repeat(32);
        let qr = format!(
            r#"{{"name":"Studio-PC","lan":"192.168.1.62","ts":"100.95.127.57","port":47890,"fp":"{fp}","os":"windows","pairing_token":"tok-123"}}"#
        );
        let parsed = SavedHost::from_pairing_json(&qr).unwrap();
        assert_eq!(parsed.name, "Studio-PC");
        assert_eq!(parsed.host_os, "windows");
        assert_eq!(parsed.lan_ip, "192.168.1.62");
        assert_eq!(parsed.tailscale_ip, "100.95.127.57");
        assert_eq!(parsed.resolved_display_target(), "primary");
        assert_eq!(parsed.candidate_socket_addrs().len(), 2);

        let saved1 = store.upsert(parsed);
        assert_eq!(store.list().len(), 1);

        // Re-importing same fingerprint merges rather than duplicating, preserving preferred_display_target.
        assert!(store.update_preferences(
            &saved1.id,
            None,
            Some(120),
            Some(false),
            Some("virtual")
        ));
        let mut updated = SavedHost::from_pairing_json(&qr).unwrap();
        updated.lan_ip = "192.168.1.99".into();
        let saved2 = store.upsert(updated);
        assert_eq!(saved2.id, saved1.id);
        assert_eq!(saved2.lan_ip, "192.168.1.99");
        assert_eq!(saved2.preferred_display_target.as_deref(), Some("virtual"));

        // Persists across reload
        let reloaded = SavedHostsStore::open(dir.join("saved-hosts.json"));
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].lan_ip, "192.168.1.99");
        assert!(reloaded.rename(&saved1.id, "Office PC"));
        assert_eq!(reloaded.get(&saved1.id).unwrap().name, "Office PC");
        assert!(reloaded.delete(&saved1.id));
        assert!(reloaded.list().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_form_parses_lan_and_tailscale_addresses() {
        let host = SavedHost::from_manual_form(
            None,
            "My Mac",
            "192.168.1.86:47890, 100.97.36.39:47890",
            "secret-tok",
            "",
            "",
            ViewerDisplayMode::Auto,
            0,
            true,
        );
        assert_eq!(host.lan_ip, "192.168.1.86");
        assert_eq!(host.tailscale_ip, "100.97.36.39");
        assert_eq!(host.port, 47890);
        assert_eq!(
            host.candidates_csv().as_deref(),
            Some("192.168.1.86:47890,100.97.36.39:47890")
        );
    }

    #[test]
    fn normalize_self_heals_corrupted_67_char_p2p_fingerprint_from_v062() {
        let p2p_hex = "c".repeat(64);
        let corrupted_67 = format!("p2p{p2p_hex}");
        assert_eq!(corrupted_67.len(), 67);

        let mut h = SavedHost {
            id: "host-1".into(),
            name: "DESKTOP-0E3PMQ9".into(),
            host_os: "windows".into(),
            lan_ip: String::new(),
            tailscale_ip: String::new(),
            port: 47890,
            fingerprint: corrupted_67,
            p2p_endpoint_id: String::new(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Auto,
            preferred_refresh_hz: 0,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 0,
        };
        h.normalize();
        assert!(h.fingerprint.is_empty());
        assert_eq!(h.p2p_endpoint_id, p2p_hex);

        // Also test 68-char "p2p:<64-hex>" with existing valid p2p_endpoint_id.
        let mut h2 = h.clone();
        h2.fingerprint = format!("p2p:{p2p_hex}");
        h2.normalize();
        assert!(h2.fingerprint.is_empty());
        assert_eq!(h2.p2p_endpoint_id, p2p_hex);
    }

    #[test]
    fn dirty_v062_p2p_fingerprint_lifecycle_write_reload_reconcile_mutate_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "vela-saved-hosts-dirty-lifecycle-{}-{}",
            now_unix_secs(),
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("saved-hosts.json");

        let p2p_legacy_67 = "a1".repeat(32);
        let p2p_colon_68 = "b2".repeat(32);
        let healthy_fp = "cd".repeat(32);
        let learned_tls_fp = "ef".repeat(32);

        // Verify validator strictly distinguishes real 64-hex TLS fingerprints from p2p peer IDs.
        assert!(SavedHost::is_valid_tls_fingerprint_hex(&healthy_fp));
        assert!(!SavedHost::is_valid_tls_fingerprint_hex(&format!(
            "p2p{p2p_legacy_67}"
        )));
        assert!(!SavedHost::is_valid_tls_fingerprint_hex(&format!(
            "p2p:{p2p_colon_68}"
        )));

        // 1. Write dirty v0.6.2 JSON directly to disk with:
        //    - 67-char colon-stripped `p2p<64hex>` in `fingerprint`
        //    - 68-char `p2p:<64hex>` in `fingerprint`
        //    - healthy sibling peer with colon-delimited uppercase TLS fingerprint
        let dirty_json = format!(
            r#"{{
  "version": 1,
  "hosts": [
    {{
      "id": "legacy-67",
      "name": "Office-Win",
      "host_os": "Windows",
      "lan_ip": "192.168.1.40",
      "tailscale_ip": "",
      "port": 47890,
      "fingerprint": "p2p{p2p_legacy_67}",
      "p2p_endpoint_id": "",
      "pairing_token": "tok-legacy",
      "display_mode": "auto",
      "preferred_refresh_hz": 120,
      "audio_enabled": true,
      "preferred_display_target": "virtual",
      "last_connected_at": 200
    }},
    {{
      "id": "legacy-68",
      "name": "Home-Mac",
      "host_os": "macOS",
      "lan_ip": "192.168.1.41",
      "tailscale_ip": "100.64.0.9",
      "port": 47890,
      "fingerprint": "p2p:{p2p_colon_68}",
      "p2p_endpoint_id": "",
      "pairing_token": "",
      "display_mode": "hd1080p",
      "preferred_refresh_hz": 60,
      "audio_enabled": false,
      "preferred_display_target": "primary",
      "last_connected_at": 150
    }},
    {{
      "id": "healthy-peer",
      "name": "Studio-Mac",
      "host_os": "macos",
      "lan_ip": "192.168.1.42",
      "tailscale_ip": "",
      "port": 47890,
      "fingerprint": "CD:CD:{rest_fp}",
      "p2p_endpoint_id": "",
      "pairing_token": "",
      "display_mode": "uhd4k",
      "preferred_refresh_hz": 60,
      "audio_enabled": true,
      "preferred_display_target": null,
      "last_connected_at": 100
    }}
  ]
}}"#,
            rest_fp = "CD".repeat(30),
        );
        std::fs::write(&store_path, dirty_json).unwrap();

        // 2. Reload from disk: dirty p2p fingerprints auto-heal without losing any peer pairing.
        let store = SavedHostsStore::open(store_path.clone());
        assert_eq!(store.list().len(), 3);

        let healed_67 = store.get("legacy-67").expect("legacy-67 preserved");
        assert!(healed_67.fingerprint.is_empty());
        assert_eq!(healed_67.p2p_endpoint_id, p2p_legacy_67);
        assert_eq!(healed_67.host_os, "windows");
        assert_eq!(healed_67.pairing_token, "tok-legacy");
        assert_eq!(
            healed_67.preferred_display_target.as_deref(),
            Some("virtual")
        );
        assert_eq!(
            store.find("", &p2p_legacy_67).map(|h| h.id),
            Some("legacy-67".to_string())
        );

        let healed_68 = store.get("legacy-68").expect("legacy-68 preserved");
        assert!(healed_68.fingerprint.is_empty());
        assert_eq!(healed_68.p2p_endpoint_id, p2p_colon_68);
        assert_eq!(healed_68.host_os, "macos");
        assert_eq!(
            store.find("", &p2p_colon_68).map(|h| h.id),
            Some("legacy-68".to_string())
        );

        let healthy = store
            .get("healthy-peer")
            .expect("healthy sibling preserved");
        assert_eq!(healthy.fingerprint, healthy_fp);

        // 3. Reconcile & Mutate: reconnecting via P2P learns the real 64-hex TLS fingerprint
        //    and deduplicates onto `legacy-67` by `p2p_endpoint_id`, preserving preferences.
        let reconciled = store.upsert(SavedHost {
            id: "transient-reconnect-id".into(),
            name: "Office-Win".into(),
            host_os: "windows".into(),
            lan_ip: "192.168.1.90".into(),
            tailscale_ip: String::new(),
            port: 47890,
            fingerprint: learned_tls_fp.clone(),
            p2p_endpoint_id: p2p_legacy_67.clone(),
            pairing_token: String::new(),
            display_mode: ViewerDisplayMode::Qhd1440p,
            preferred_refresh_hz: 120,
            audio_enabled: true,
            preferred_display_target: None,
            last_connected_at: 300,
        });
        assert_eq!(reconciled.id, "legacy-67");
        assert_eq!(reconciled.fingerprint, learned_tls_fp);
        assert_eq!(reconciled.p2p_endpoint_id, p2p_legacy_67);
        assert_eq!(
            reconciled.preferred_display_target.as_deref(),
            Some("virtual")
        );
        assert_eq!(store.list().len(), 3, "reconcile must not duplicate host");

        // 4. Verify persisted JSON on disk is sanitized and survives a second reload intact.
        let persisted_raw = std::fs::read_to_string(&store_path).unwrap();
        assert!(
            !persisted_raw.contains(&format!("p2p{p2p_legacy_67}")),
            "persisted JSON must no longer contain dirty 67-char p2p fingerprint"
        );
        assert!(
            !persisted_raw.contains(&format!("p2p:{p2p_colon_68}")),
            "persisted JSON must no longer contain dirty 68-char p2p: fingerprint"
        );

        let reloaded = SavedHostsStore::open(store_path.clone());
        assert_eq!(reloaded.list().len(), 3);
        let reloaded_67 = reloaded.get("legacy-67").unwrap();
        assert_eq!(reloaded_67.fingerprint, learned_tls_fp);
        assert_eq!(reloaded_67.p2p_endpoint_id, p2p_legacy_67);
        assert_eq!(reloaded_67.lan_ip, "192.168.1.90");
        assert_eq!(reloaded_67.display_mode, ViewerDisplayMode::Qhd1440p);
        assert_eq!(
            reloaded_67.preferred_display_target.as_deref(),
            Some("virtual")
        );
        assert_eq!(
            reloaded.get("legacy-68").unwrap().p2p_endpoint_id,
            p2p_colon_68
        );
        assert_eq!(
            reloaded.get("healthy-peer").unwrap().fingerprint,
            healthy_fp
        );

        // 5. Also verify legacy raw array format (without SavedHostsEnvelope) heals and upgrades.
        let legacy_array_path = dir.join("legacy-array.json");
        let legacy_array_json =
            format!(r#"[{{"id":"arr-1","name":"LegacyArr","fingerprint":"p2p{p2p_legacy_67}"}}]"#);
        std::fs::write(&legacy_array_path, legacy_array_json).unwrap();
        let arr_store = SavedHostsStore::open(legacy_array_path.clone());
        let arr_host = arr_store.get("arr-1").expect("legacy array host loaded");
        assert!(arr_host.fingerprint.is_empty());
        assert_eq!(arr_host.p2p_endpoint_id, p2p_legacy_67);
        assert!(arr_store.rename("arr-1", "LegacyArr Renamed"));
        let upgraded = SavedHostsStore::open(legacy_array_path);
        assert_eq!(upgraded.get("arr-1").unwrap().name, "LegacyArr Renamed");
        assert_eq!(
            upgraded.get("arr-1").unwrap().p2p_endpoint_id,
            p2p_legacy_67
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
