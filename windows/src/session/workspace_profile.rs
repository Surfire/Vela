//! Per-client adaptive workspace profile store (`workspace-profiles.json`) achieving parity with
//! macOS Vela Wave 2's `WorkspaceProfileStore`.
//!
//! Persists each Android device's preferred `display_placement`, `target_refresh_hz`, `color_mode`,
//! and `preferred_scale` via hardened atomic writes (LRU cap `64`), recovering gracefully from
//! missing or corrupted files.

use crate::capture::VideoColorMode;
use crate::config;
use crate::display::sanitize_display_target;
use crate::display::vdd::DisplayPlacement;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of per-client device profiles retained on disk (LRU eviction).
pub const MAX_WORKSPACE_PROFILES: usize = 64;

/// Saved workspace preferences for one Android client device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceProfile {
    #[serde(default = "default_placement_wire")]
    pub display_placement: String,
    #[serde(default = "default_refresh_hz")]
    pub target_refresh_hz: u16,
    #[serde(default = "default_color_mode_wire")]
    pub color_mode: String,
    #[serde(default = "default_preferred_scale")]
    pub preferred_scale: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_display_target: Option<String>,
    #[serde(default)]
    pub updated_at_epoch_sec: u64,
}

fn default_placement_wire() -> String {
    DisplayPlacement::Corner.wire_value().to_string()
}

fn default_refresh_hz() -> u16 {
    60
}

fn default_color_mode_wire() -> String {
    VideoColorMode::Auto.as_wire().to_string()
}

fn default_preferred_scale() -> u8 {
    1
}

impl Default for WorkspaceProfile {
    fn default() -> Self {
        Self {
            display_placement: default_placement_wire(),
            target_refresh_hz: default_refresh_hz(),
            color_mode: default_color_mode_wire(),
            preferred_scale: default_preferred_scale(),
            preferred_display_target: None,
            updated_at_epoch_sec: 0,
        }
    }
}

impl WorkspaceProfile {
    pub fn normalized(mut self) -> Self {
        self.display_placement = DisplayPlacement::from_wire(&self.display_placement)
            .wire_value()
            .to_string();
        self.target_refresh_hz = self.target_refresh_hz.clamp(30, 120);
        self.color_mode = VideoColorMode::from_wire(&self.color_mode)
            .as_wire()
            .to_string();
        self.preferred_scale = self.preferred_scale.clamp(1, 3);
        self.preferred_display_target = self
            .preferred_display_target
            .as_deref()
            .and_then(sanitize_display_target);
        self
    }

    pub fn placement(&self) -> DisplayPlacement {
        DisplayPlacement::from_wire(&self.display_placement)
    }

    pub fn color_mode_enum(&self) -> VideoColorMode {
        VideoColorMode::from_wire(&self.color_mode)
    }
}

/// Normalizes a client identity / device name into a stable map key (empty -> `None`).
pub fn normalize_client_key(raw: &str) -> Option<String> {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else if !ch.is_control() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
        if out.len() >= 96 {
            break;
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn now_epoch_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Resolves the on-disk path for `workspace-profiles.json`:
/// - Under `LocalSystem` (`VelaHostService --session-agent`), shares
///   `%ProgramData%\Vela\workspace-profiles.json` across `PreLogon` and user session handoffs.
/// - Under interactive user mode, stores alongside `config.json` in `%APPDATA%\Vela\`.
pub fn resolve_workspace_profiles_path(
    is_system: bool,
    program_data_dir: &Path,
    user_config_path: &Path,
) -> PathBuf {
    if is_system {
        program_data_dir.join("workspace-profiles.json")
    } else {
        user_config_path.with_file_name("workspace-profiles.json")
    }
}

/// Returns the default on-disk path for per-client workspace profiles (`workspace-profiles.json`).
pub fn default_workspace_profiles_path() -> PathBuf {
    resolve_workspace_profiles_path(
        crate::service::is_running_as_system(),
        &config::program_data_dir(),
        &config::active_user_config_path(),
    )
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct PersistedProfiles {
    #[serde(default = "default_schema_version")]
    version: u8,
    #[serde(default)]
    profiles: HashMap<String, WorkspaceProfile>,
}

fn default_schema_version() -> u8 {
    1
}

/// Thread-safe, crash-safe per-client workspace profile store with LRU eviction at cap `64`.
pub struct WorkspaceProfileStore {
    path: PathBuf,
    profiles: Mutex<HashMap<String, WorkspaceProfile>>,
}

impl WorkspaceProfileStore {
    /// Loads profiles from `path`, recovering cleanly to an empty store on missing or corrupt JSON.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let profiles = Self::read_from_disk(&path);
        Self {
            path,
            profiles: Mutex::new(profiles),
        }
    }

    /// Loads profiles from [`default_workspace_profiles_path()`].
    pub fn load_default() -> Self {
        Self::load(default_workspace_profiles_path())
    }

    fn read_from_disk(path: &Path) -> HashMap<String, WorkspaceProfile> {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return HashMap::new();
        };
        let Ok(parsed) = serde_json::from_str::<PersistedProfiles>(&raw) else {
            tracing::warn!(
                "Ignoring corrupted workspace profiles file {}; starting fresh",
                path.display()
            );
            return HashMap::new();
        };
        let mut clean = HashMap::with_capacity(parsed.profiles.len().min(MAX_WORKSPACE_PROFILES));
        for (k, v) in parsed.profiles {
            if let Some(norm_key) = normalize_client_key(&k) {
                clean.insert(norm_key, v.normalized());
            }
        }
        Self::prune_lru(&mut clean);
        clean
    }

    fn prune_lru(map: &mut HashMap<String, WorkspaceProfile>) {
        while map.len() > MAX_WORKSPACE_PROFILES {
            let oldest_key = map
                .iter()
                .min_by(|(k1, v1), (k2, v2)| {
                    v1.updated_at_epoch_sec
                        .cmp(&v2.updated_at_epoch_sec)
                        .then_with(|| k1.cmp(k2))
                })
                .map(|(k, _)| k.clone());
            if let Some(key) = oldest_key {
                map.remove(&key);
            } else {
                break;
            }
        }
    }

    /// Returns the saved [`WorkspaceProfile`] for `client_id_or_name`, if present.
    pub fn get(&self, client_id_or_name: &str) -> Option<WorkspaceProfile> {
        let key = normalize_client_key(client_id_or_name)?;
        self.profiles
            .lock()
            .ok()
            .and_then(|map| map.get(&key).cloned())
    }

    /// Inserts or updates a client's profile, enforces LRU cap `64`, and persists atomically.
    pub fn upsert(&self, client_id_or_name: &str, mut profile: WorkspaceProfile) -> bool {
        let Some(key) = normalize_client_key(client_id_or_name) else {
            return false;
        };
        profile = profile.normalized();
        if profile.updated_at_epoch_sec == 0 {
            profile.updated_at_epoch_sec = now_epoch_sec().max(1);
        }

        let snapshot = {
            let Ok(mut map) = self.profiles.lock() else {
                return false;
            };
            map.insert(key, profile);
            Self::prune_lru(&mut map);
            PersistedProfiles {
                version: 1,
                profiles: map.clone(),
            }
        };

        if let Ok(json) = serde_json::to_string_pretty(&snapshot) {
            if let Err(err) =
                config::write_file_atomic_hardened(&self.path, format!("{json}\n").as_bytes())
            {
                tracing::warn!(
                    "Failed to persist workspace profiles to {}: {err:#}",
                    self.path.display()
                );
                return false;
            }
            return true;
        }
        false
    }

    pub fn len(&self) -> usize {
        self.profiles.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_client_keys_and_persists_per_device_profiles() {
        assert_eq!(
            normalize_client_key("  MatePad   Pro 13.2 "),
            Some("matepad pro 13.2".to_string())
        );
        assert_eq!(normalize_client_key("   \t\n "), None);

        let dir = std::env::temp_dir().join(format!(
            "vela-win-workspace-profiles-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace-profiles.json");

        let store = WorkspaceProfileStore::load(&path);
        assert!(store.is_empty());

        assert!(store.upsert(
            "Pixel 9 Pro",
            WorkspaceProfile {
                display_placement: "right".into(),
                target_refresh_hz: 120,
                color_mode: "10bit_420".into(),
                preferred_scale: 2,
                preferred_display_target: Some(" PRIMARY ".into()),
                updated_at_epoch_sec: 1000,
            }
        ));
        assert!(store.upsert(
            "MatePad 11",
            WorkspaceProfile {
                display_placement: "left".into(),
                target_refresh_hz: 90,
                color_mode: "8bit_420".into(),
                preferred_scale: 2,
                preferred_display_target: Some(r"physical:\\.\DISPLAY3".into()),
                updated_at_epoch_sec: 1001,
            }
        ));

        // Reload from disk and verify per-device isolation.
        let reloaded = WorkspaceProfileStore::load(&path);
        assert_eq!(reloaded.len(), 2);
        let pixel = reloaded.get("pixel 9 pro").unwrap();
        assert_eq!(pixel.placement(), DisplayPlacement::Right);
        assert_eq!(pixel.target_refresh_hz, 120);
        assert_eq!(pixel.color_mode_enum(), VideoColorMode::Hdr10Bit420);
        assert_eq!(pixel.preferred_scale, 2);
        assert_eq!(pixel.preferred_display_target.as_deref(), Some("primary"));

        let pad = reloaded.get("MATEPAD 11").unwrap();
        assert_eq!(pad.placement(), DisplayPlacement::Left);
        assert_eq!(pad.target_refresh_hz, 90);
        assert_eq!(pad.color_mode_enum(), VideoColorMode::Sdr8Bit420);
        assert_eq!(
            pad.preferred_display_target.as_deref(),
            Some(r"physical:\\.\DISPLAY3")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn backward_compatible_with_legacy_v05_json_and_sanitizes_invalid_targets() {
        let dir =
            std::env::temp_dir().join(format!("vela-win-workspace-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace-profiles.json");

        let legacy_json = r#"{
  "version": 1,
  "profiles": {
    "macbook pro": {
      "display_placement": "right",
      "target_refresh_hz": 120,
      "color_mode": "auto",
      "preferred_scale": 2,
      "updated_at_epoch_sec": 500
    },
    "bad target device": {
      "display_placement": "corner",
      "target_refresh_hz": 60,
      "color_mode": "auto",
      "preferred_scale": 1,
      "preferred_display_target": "bogus:target",
      "updated_at_epoch_sec": 501
    }
  }
}"#;
        std::fs::write(&path, legacy_json.as_bytes()).unwrap();
        let store = WorkspaceProfileStore::load(&path);
        assert_eq!(store.len(), 2);
        let mac = store.get("MacBook Pro").unwrap();
        assert_eq!(mac.preferred_display_target, None);
        assert_eq!(mac.placement(), DisplayPlacement::Right);
        assert_eq!(mac.target_refresh_hz, 120);

        let bad = store.get("bad target device").unwrap();
        assert_eq!(bad.preferred_display_target, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enforces_lru_cap_64_and_recovers_from_corrupted_json() {
        let dir =
            std::env::temp_dir().join(format!("vela-win-workspace-lru-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("workspace-profiles.json");

        // Corrupted JSON recovers cleanly instead of panicking.
        std::fs::write(&path, b"{not-valid-json").unwrap();
        let store = WorkspaceProfileStore::load(&path);
        assert!(store.is_empty());

        for i in 1..=70u64 {
            assert!(store.upsert(
                &format!("device-{i:02}"),
                WorkspaceProfile {
                    display_placement: "corner".into(),
                    target_refresh_hz: 60,
                    color_mode: "auto".into(),
                    preferred_scale: 1,
                    preferred_display_target: None,
                    updated_at_epoch_sec: i,
                }
            ));
        }
        assert_eq!(store.len(), MAX_WORKSPACE_PROFILES);
        // Oldest 6 entries (device-01..device-06) must be evicted; newest retained.
        assert!(store.get("device-01").is_none());
        assert!(store.get("device-06").is_none());
        assert!(store.get("device-07").is_some());
        assert!(store.get("device-70").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolves_shared_programdata_workspace_profiles_path_under_system_service() {
        let prog_data = Path::new(r"C:\ProgramData\Vela");
        let user_cfg = PathBuf::from("AppData")
            .join("Roaming")
            .join("Vela")
            .join("config.json");
        assert_eq!(
            resolve_workspace_profiles_path(true, prog_data, &user_cfg),
            prog_data.join("workspace-profiles.json")
        );
        assert_eq!(
            resolve_workspace_profiles_path(false, prog_data, &user_cfg),
            user_cfg.with_file_name("workspace-profiles.json")
        );
    }
}
