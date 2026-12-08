//! Persistent settings JSON for Vela Windows Host (`%APPDATA%\Vela\config.json`).

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use vela_protocol::DEFAULT_PORT;

/// Release channel for automatic/manual update checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Prerelease,
}

impl UpdateChannel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "prerelease",
        }
    }
}

/// Persistent host configuration stored in `%APPDATA%\Vela\config.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostConfig {
    pub port: u16,
    pub launch_at_login: bool,
    pub clipboard_sync: bool,
    pub p2p_enabled: bool,
    pub custom_relay_url: String,
    pub prefer_virtual_display: bool,
    pub update_channel: UpdateChannel,
    pub audio_enabled: bool,
    pub language: String,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            launch_at_login: false,
            clipboard_sync: true,
            p2p_enabled: true,
            custom_relay_url: String::new(),
            prefer_virtual_display: true,
            update_channel: UpdateChannel::Stable,
            audio_enabled: true,
            language: "zh-Hans".to_string(),
        }
    }
}

impl HostConfig {
    /// Normalizes fields after deserialization or user edit so invalid values never persist.
    pub fn normalize(&mut self) {
        if self.port == 0 {
            self.port = DEFAULT_PORT;
        }
        self.custom_relay_url = normalize_relay_url(&self.custom_relay_url);
        let lang = self.language.trim();
        if lang.eq_ignore_ascii_case("en") || lang.eq_ignore_ascii_case("en-us") {
            self.language = "en".to_string();
        } else {
            self.language = "zh-Hans".to_string();
        }
    }

    /// Loads configuration from `path`, falling back to defaults when the file is absent.
    pub fn load_from(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse config JSON {}", path.display()))?;
        cfg.normalize();
        Ok(cfg)
    }

    /// Persists configuration atomically (write temp file + rename) to `path`.
    pub fn save_to(&self, path: &Path) -> Result<()> {
        let mut clean = self.clone();
        clean.normalize();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create config directory {}", parent.display())
            })?;
        }
        let json = serde_json::to_string_pretty(&clean).context("failed to serialize config")?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, format!("{json}\n"))
            .with_context(|| format!("failed to write temp config {}", tmp.display()))?;
        if let Err(err) = fs::rename(&tmp, path) {
            // On Windows, `fs::rename` over an existing file can fail in some environments;
            // fall back cleanly to remove + rename while preserving atomicity best-effort.
            if path.exists() {
                let _ = fs::remove_file(path);
                fs::rename(&tmp, path).with_context(|| {
                    format!(
                        "failed to replace config {} after retry ({err})",
                        path.display()
                    )
                })?;
            } else {
                let _ = fs::remove_file(&tmp);
                return Err(err)
                    .with_context(|| format!("failed to move temp config to {}", path.display()));
            }
        }
        Ok(())
    }

    /// Loads from the default OS configuration path (`%APPDATA%\Vela\config.json` on Windows).
    pub fn load_default() -> Result<Self> {
        Self::load_from(&default_config_path())
    }

    /// Saves to the default OS configuration path.
    pub fn save_default(&self) -> Result<()> {
        self.save_to(&default_config_path())
    }
}

/// Validates and trims a custom P2P relay URL (must be empty or start with `https://`).
pub fn normalize_relay_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("https://") && !trimmed.chars().any(char::is_whitespace) {
        trimmed.trim_end_matches('/').to_string()
    } else {
        String::new()
    }
}

/// Returns `%APPDATA%\Vela` on Windows, or `$HOME/.config/vela` on Unix.
pub fn app_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA")
            && !appdata.is_empty()
        {
            return PathBuf::from(appdata).join("Vela");
        }
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile)
                .join("AppData")
                .join("Roaming")
                .join("Vela");
        }
        PathBuf::from("Vela")
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            && !xdg.is_empty()
        {
            return PathBuf::from(xdg).join("vela");
        }
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join(".config").join("vela");
        }
        std::env::temp_dir().join("vela")
    }
}

/// Returns `%LOCALAPPDATA%\Vela\WebView2` on Windows for the isolated WebView2 profile.
pub fn webview_user_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA")
            && !local.is_empty()
        {
            return PathBuf::from(local).join("Vela").join("WebView2");
        }
    }
    app_data_dir().join("WebView2")
}

/// Returns `%APPDATA%\Vela\config.json` on Windows.
pub fn default_config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

/// Returns `%APPDATA%\Vela\certs` for persistent host TLS identity storage.
pub fn default_cert_dir() -> PathBuf {
    app_data_dir().join("certs")
}

/// Returns the default incoming file-transfer directory (`%USERPROFILE%\Downloads\Vela`).
pub fn default_downloads_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return PathBuf::from(profile).join("Downloads").join("Vela");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME")
            && !home.is_empty()
        {
            return PathBuf::from(home).join("Downloads").join("Vela");
        }
    }
    app_data_dir().join("Downloads")
}

/// Enables or disables launching Vela Host at Windows sign-in
/// (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Vela`).
pub fn set_launch_at_login(enabled: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        use windows::Win32::System::Registry::{
            HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
            RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
        };
        use windows::core::{HRESULT, PCWSTR, w};

        struct RegKeyGuard(HKEY);
        impl Drop for RegKeyGuard {
            fn drop(&mut self) {
                if !self.0.is_invalid() {
                    unsafe {
                        let _ = RegCloseKey(self.0);
                    }
                }
            }
        }

        const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

        if enabled {
            let exe = std::env::current_exe().context("failed to resolve current executable")?;
            let command = format!("\"{}\" --background", exe.display());
            let bytes: Vec<u8> = command
                .encode_utf16()
                .chain(std::iter::once(0))
                .flat_map(u16::to_le_bytes)
                .collect();

            let mut hkey = HKEY::default();
            let status = unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    RUN_SUBKEY,
                    None,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_SET_VALUE,
                    None,
                    &mut hkey,
                    None,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    status.0,
                )))
                .context("RegCreateKeyExW failed for HKCU Run key");
            }
            let _guard = RegKeyGuard(hkey);

            let set_status =
                unsafe { RegSetValueExW(hkey, w!("Vela"), None, REG_SZ, Some(&bytes)) };
            if set_status != ERROR_SUCCESS {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    set_status.0,
                )))
                .context("RegSetValueExW failed for Vela launch-at-login value");
            }
        } else {
            let mut hkey = HKEY::default();
            let status = unsafe {
                RegOpenKeyExW(
                    HKEY_CURRENT_USER,
                    RUN_SUBKEY,
                    None,
                    KEY_SET_VALUE,
                    &mut hkey,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if status != ERROR_SUCCESS {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    status.0,
                )))
                .context("RegOpenKeyExW failed for HKCU Run key");
            }
            let _guard = RegKeyGuard(hkey);

            let del_status = unsafe { RegDeleteValueW(hkey, w!("Vela")) };
            if del_status != ERROR_SUCCESS && del_status != ERROR_FILE_NOT_FOUND {
                return Err(windows::core::Error::from_hresult(HRESULT::from_win32(
                    del_status.0,
                )))
                .context("RegDeleteValueW failed for Vela launch-at-login value");
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = enabled;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_config_path(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir()
            .join(format!("vela-win-config-{tag}-{nanos}"))
            .join("config.json")
    }

    #[test]
    fn config_roundtrip_and_normalization() {
        let path = temp_config_path("roundtrip");
        let cfg = HostConfig {
            port: 48000,
            launch_at_login: true,
            clipboard_sync: false,
            p2p_enabled: true,
            custom_relay_url: "  https://relay.vela.example/  ".to_string(),
            prefer_virtual_display: false,
            update_channel: UpdateChannel::Prerelease,
            audio_enabled: false,
            language: "en-US".to_string(),
        };
        cfg.save_to(&path).unwrap();

        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded.port, 48000);
        assert!(loaded.launch_at_login);
        assert!(!loaded.clipboard_sync);
        assert!(loaded.p2p_enabled);
        assert_eq!(loaded.custom_relay_url, "https://relay.vela.example");
        assert!(!loaded.prefer_virtual_display);
        assert_eq!(loaded.update_channel, UpdateChannel::Prerelease);
        assert!(!loaded.audio_enabled);
        assert_eq!(loaded.language, "en");

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn config_partial_json_and_unsafe_values_fallback_cleanly() {
        let path = temp_config_path("partial");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"port":0,"custom_relay_url":"http://insecure.local","update_channel":"stable"}"#,
        )
        .unwrap();

        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded.port, DEFAULT_PORT);
        assert_eq!(loaded.custom_relay_url, "");
        assert!(loaded.clipboard_sync);
        assert!(loaded.prefer_virtual_display);
        assert_eq!(loaded.update_channel, UpdateChannel::Stable);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn missing_config_returns_defaults() {
        let path = temp_config_path("missing");
        let loaded = HostConfig::load_from(&path).unwrap();
        assert_eq!(loaded, HostConfig::default());
    }
}
