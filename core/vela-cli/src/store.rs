//! Independent CLI Ed25519 identity (`~/.config/vela-cli/identity/`, 0o600) and saved-host store.
//!
//! Cryptographic separation invariant:
//! - `vela-cli` ALWAYS generates and persists its own independent Ed25519 keypair so a host can
//!   assign `observe_only` / `virtual_only` / `full_control` or revoke the AI agent independently
//!   of any human Desktop Viewer on the same machine.
//! - `import_desktop_hosts()` copies ONLY host addresses/fingerprints/P2P IDs from Vela Desktop
//!   Viewer's `saved-hosts.json` (never reads or shares Desktop Viewer's private key).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use vela_domain::PairingPayload;
use vela_protocol::DEFAULT_PORT;
use vela_transport::{ClientIdentity, set_client_identity_dir};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedCliHost {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub host_os: String,
    #[serde(default)]
    pub addresses: Vec<String>,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default)]
    pub p2p_endpoint_id: String,
    #[serde(default)]
    pub last_connected_unix: u64,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

impl SavedCliHost {
    pub fn candidate_socket_strings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for addr in &self.addresses {
            let trimmed = addr.trim();
            if trimmed.is_empty() {
                continue;
            }
            let full = if trimmed.contains(':') {
                trimmed.to_string()
            } else {
                format!("{trimmed}:{}", self.port)
            };
            if !out.contains(&full) {
                out.push(full);
            }
        }
        out
    }

    pub fn from_pairing_payload(payload: &PairingPayload) -> Self {
        let mut addresses = payload.ips.clone();
        if addresses.is_empty() && !payload.host.is_empty() {
            addresses.push(payload.host.clone());
        }
        let id = if !payload.fp.is_empty() {
            payload.fp[..payload.fp.len().min(12)].to_string()
        } else if let Some(ref p2p) = payload.p2p {
            p2p[..p2p.len().min(12)].to_string()
        } else {
            slugify(&payload.host)
        };
        Self {
            id,
            name: payload.host.clone(),
            host_os: payload
                .os
                .clone()
                .unwrap_or_else(|| "unknown".into())
                .to_ascii_lowercase(),
            addresses,
            port: payload.port,
            fingerprint: payload.fp.clone(),
            p2p_endpoint_id: payload.p2p.clone().unwrap_or_default(),
            last_connected_unix: now_unix_secs(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HostsFile {
    version: u32,
    hosts: Vec<SavedCliHost>,
}

pub fn config_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("VELA_CLI_CONFIG_DIR")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("vela-cli")
}

pub fn state_dir() -> PathBuf {
    crate::core::telemetry::default_state_dir()
}

pub fn identity_dir() -> PathBuf {
    config_dir().join("identity")
}

pub fn hosts_file_path() -> PathBuf {
    config_dir().join("hosts.json")
}

pub fn daemon_socket_path() -> PathBuf {
    state_dir().join("daemon.sock")
}

pub fn ensure_cli_identity() -> Result<ClientIdentity, String> {
    let dir = identity_dir();
    let id = set_client_identity_dir(Some(dir))
        .map_err(|e| format!("failed to initialize CLI Ed25519 identity: {e}"))?;
    Ok((*id).clone())
}

pub fn cli_client_id() -> String {
    let host = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "local".into());
    format!("vela-agent-cli@{}", slugify(&host))
}

pub fn load_hosts() -> Result<Vec<SavedCliHost>, String> {
    load_hosts_from(&hosts_file_path())
}

pub fn load_hosts_from(path: &Path) -> Result<Vec<SavedCliHost>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read hosts store failed: {e}"))?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    let parsed: HostsFile =
        serde_json::from_str(&raw).map_err(|e| format!("parse hosts store failed: {e}"))?;
    Ok(parsed.hosts)
}

pub fn save_hosts_to(path: &Path, hosts: &[SavedCliHost]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
    }
    let file = HostsFile {
        version: 1,
        hosts: hosts.to_vec(),
    };
    let json = serde_json::to_vec_pretty(&file)
        .map_err(|e| format!("serialize hosts store failed: {e}"))?;
    let tmp = path.with_extension("tmp");
    write_private_atomic(&tmp, path, &json)
        .map_err(|e| format!("write hosts store failed: {e}"))?;
    Ok(())
}

pub fn upsert_host(incoming: SavedCliHost) -> Result<SavedCliHost, String> {
    upsert_host_in(&hosts_file_path(), incoming)
}

pub fn upsert_host_in(path: &Path, incoming: SavedCliHost) -> Result<SavedCliHost, String> {
    let mut hosts = load_hosts_from(path)?;
    let idx = hosts.iter().position(|existing| {
        existing.id == incoming.id
            || (!incoming.fingerprint.is_empty()
                && !existing.fingerprint.is_empty()
                && existing
                    .fingerprint
                    .eq_ignore_ascii_case(&incoming.fingerprint))
            || (!incoming.p2p_endpoint_id.is_empty()
                && !existing.p2p_endpoint_id.is_empty()
                && existing.p2p_endpoint_id == incoming.p2p_endpoint_id)
            || existing.name.eq_ignore_ascii_case(&incoming.name)
    });

    let merged = if let Some(i) = idx {
        let prev = &hosts[i];
        let mut addrs = prev.addresses.clone();
        for a in &incoming.addresses {
            if !a.trim().is_empty() && !addrs.contains(a) {
                addrs.push(a.clone());
            }
        }
        let m = SavedCliHost {
            id: prev.id.clone(),
            name: if incoming.name.trim().is_empty() {
                prev.name.clone()
            } else {
                incoming.name
            },
            host_os: if incoming.host_os == "unknown" || incoming.host_os.is_empty() {
                prev.host_os.clone()
            } else {
                incoming.host_os
            },
            addresses: addrs,
            port: if incoming.port == 0 {
                prev.port
            } else {
                incoming.port
            },
            fingerprint: if incoming.fingerprint.is_empty() {
                prev.fingerprint.clone()
            } else {
                incoming.fingerprint
            },
            p2p_endpoint_id: if incoming.p2p_endpoint_id.is_empty() {
                prev.p2p_endpoint_id.clone()
            } else {
                incoming.p2p_endpoint_id
            },
            last_connected_unix: prev.last_connected_unix.max(incoming.last_connected_unix),
        };
        hosts[i] = m.clone();
        m
    } else {
        hosts.push(incoming.clone());
        incoming
    };

    save_hosts_to(path, &hosts)?;
    Ok(merged)
}

pub fn remove_host(query: &str) -> Result<bool, String> {
    let path = hosts_file_path();
    let mut hosts = load_hosts_from(&path)?;
    let before = hosts.len();
    let q = query.trim().to_ascii_lowercase();
    hosts.retain(|h| {
        h.id.to_ascii_lowercase() != q
            && h.name.to_ascii_lowercase() != q
            && !h.fingerprint.to_ascii_lowercase().starts_with(&q)
    });
    let removed = hosts.len() != before;
    if removed {
        save_hosts_to(&path, &hosts)?;
    }
    Ok(removed)
}

pub fn resolve_host(query: &str) -> Result<SavedCliHost, String> {
    let hosts = load_hosts()?;
    let q = query.trim();
    if let Some(found) = hosts.iter().find(|h| {
        h.id.eq_ignore_ascii_case(q)
            || h.name.eq_ignore_ascii_case(q)
            || (!h.fingerprint.is_empty()
                && q.len() >= 6
                && h.fingerprint
                    .to_ascii_lowercase()
                    .starts_with(&q.to_ascii_lowercase()))
    }) {
        return Ok(found.clone());
    }
    // Allow direct ad-hoc `ip:port` or `127.0.0.1` connection target.
    if q.contains('.') || q.contains(':') || q.eq_ignore_ascii_case("localhost") {
        let (addr, port) = split_host_port(q, DEFAULT_PORT);
        return Ok(SavedCliHost {
            id: slugify(q),
            name: addr.clone(),
            host_os: "unknown".into(),
            addresses: vec![addr],
            port,
            fingerprint: String::new(),
            p2p_endpoint_id: String::new(),
            last_connected_unix: now_unix_secs(),
        });
    }
    Err(format!(
        "host '{query}' not found in saved CLI hosts (run `vela hosts list` or `vela pair ...`)"
    ))
}

/// Read-only import of host connection metadata from Vela Desktop Viewer (`saved-hosts.json`).
/// Never reads or copies Desktop Viewer private keys.
pub fn import_desktop_hosts() -> Result<Vec<SavedCliHost>, String> {
    let desktop_path = desktop_saved_hosts_path()
        .ok_or_else(|| "could not locate Desktop Viewer saved-hosts.json".to_string())?;
    if !desktop_path.exists() {
        return Err(format!(
            "Desktop Viewer saved-hosts.json not found at {}",
            desktop_path.display()
        ));
    }
    import_desktop_hosts_from(&desktop_path, &hosts_file_path())
}

pub fn import_desktop_hosts_from(
    desktop_path: &Path,
    cli_hosts_path: &Path,
) -> Result<Vec<SavedCliHost>, String> {
    #[derive(Deserialize)]
    struct DesktopEnvelope {
        #[serde(default)]
        hosts: Vec<DesktopHost>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct DesktopHost {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        host_os: String,
        #[serde(default)]
        lan_ip: String,
        #[serde(default)]
        tailscale_ip: String,
        #[serde(default = "default_port")]
        port: u16,
        #[serde(default)]
        fingerprint: String,
        #[serde(default)]
        p2p_endpoint_id: String,
    }

    let raw = fs::read_to_string(desktop_path)
        .map_err(|e| format!("read desktop saved-hosts.json failed: {e}"))?;
    let parsed: DesktopEnvelope = serde_json::from_str(&raw)
        .map_err(|e| format!("parse desktop saved-hosts.json failed: {e}"))?;
    let mut imported = Vec::new();
    for h in parsed.hosts {
        let mut addresses = Vec::new();
        if !h.lan_ip.trim().is_empty() {
            addresses.push(h.lan_ip.trim().to_string());
        }
        if !h.tailscale_ip.trim().is_empty() && !addresses.contains(&h.tailscale_ip) {
            addresses.push(h.tailscale_ip.trim().to_string());
        }
        let id = if !h.fingerprint.is_empty() {
            h.fingerprint[..h.fingerprint.len().min(12)].to_ascii_lowercase()
        } else if !h.id.is_empty() {
            h.id
        } else {
            slugify(&h.name)
        };
        let saved = upsert_host_in(
            cli_hosts_path,
            SavedCliHost {
                id,
                name: if h.name.trim().is_empty() {
                    "Vela Host".into()
                } else {
                    h.name
                },
                host_os: if h.host_os.is_empty() {
                    "unknown".into()
                } else {
                    h.host_os.to_ascii_lowercase()
                },
                addresses,
                port: if h.port == 0 { DEFAULT_PORT } else { h.port },
                fingerprint: h.fingerprint.to_ascii_lowercase(),
                p2p_endpoint_id: h.p2p_endpoint_id,
                last_connected_unix: now_unix_secs(),
            },
        )?;
        imported.push(saved);
    }
    Ok(imported)
}

fn desktop_saved_hosts_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    #[cfg(target_os = "macos")]
    {
        Some(
            home.join("Library")
                .join("Application Support")
                .join("VelaHost")
                .join("saved-hosts.json"),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("Vela").join("saved-hosts.json"))
            .or_else(|| {
                Some(
                    home.join(".config")
                        .join("VelaHost")
                        .join("saved-hosts.json"),
                )
            })
    }
}

pub fn split_host_port(raw: &str, fallback_port: u16) -> (String, u16) {
    let trimmed = raw.trim();
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
        && !h.contains(':')
    {
        return (h.to_string(), port);
    }
    (trimmed.to_string(), fallback_port)
}

fn slugify(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = s.trim_matches('-');
    if trimmed.is_empty() {
        "host".into()
    } else {
        trimmed.to_string()
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn write_private_atomic(tmp: &Path, dst: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(tmp, dst)?;
        fs::set_permissions(dst, fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        fs::write(tmp, bytes)?;
        fs::rename(tmp, dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_desktop_hosts_metadata_without_touching_keys() {
        let dir = std::env::temp_dir().join(format!("vela_cli_store_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let desktop_file = dir.join("saved-hosts.json");
        let fp = "ab".repeat(32);
        let desktop_json = format!(
            r#"{{"version":1,"hosts":[{{"id":"h1","name":"Studio Mac","hostOs":"macos","lanIp":"192.168.1.50","tailscaleIp":"100.64.0.9","port":47890,"fingerprint":"{fp}","p2pEndpointId":"node-abc"}}]}}"#
        );
        fs::write(&desktop_file, desktop_json).unwrap();

        let cli_file = dir.join("hosts.json");
        let imported = import_desktop_hosts_from(&desktop_file, &cli_file).unwrap();
        assert_eq!(imported.len(), 1);
        assert_eq!(imported[0].name, "Studio Mac");
        assert_eq!(imported[0].addresses, vec!["192.168.1.50", "100.64.0.9"]);
        assert_eq!(imported[0].fingerprint, fp);

        let reloaded = load_hosts_from(&cli_file).unwrap();
        assert_eq!(reloaded.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
