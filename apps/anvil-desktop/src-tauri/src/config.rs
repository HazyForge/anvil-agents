use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    Local,
    Peer,
    Remote,
}

impl Default for ConnectionKind {
    fn default() -> Self {
        Self::Local
    }
}

pub const DEFAULT_ISO_STUDIO_PORT: u16 = 4177;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionProfile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    #[serde(default)]
    pub kind: ConnectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<DateTime<Utc>>,
}

/// Redacted profile metadata safe to expose to the WebView (never contains `bearer_token`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicConnectionProfile {
    pub id: String,
    pub name: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub studio_url: Option<String>,
    pub resolved_studio_url: String,
    pub has_token: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_label: Option<String>,
    pub kind: ConnectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_connected_at: Option<DateTime<Utc>>,
}

impl From<&ConnectionProfile> for PublicConnectionProfile {
    fn from(p: &ConnectionProfile) -> Self {
        Self {
            id: p.id.clone(),
            name: p.name.clone(),
            base_url: p.base_url.clone(),
            studio_url: p.studio_url.clone(),
            resolved_studio_url: resolve_studio_url(
                &p.base_url,
                p.studio_url.as_deref(),
                None,
                None,
            ),
            has_token: p
                .bearer_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty()),
            device_id: p.device_id.clone(),
            device_label: p.device_label.clone(),
            kind: p.kind,
            last_connected_at: p.last_connected_at,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPrefs {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub pending_replies: bool,
    #[serde(default = "default_true")]
    pub browser_handoffs: bool,
    #[serde(default = "default_true")]
    pub finished_runs: bool,
    #[serde(default = "default_true")]
    pub only_when_unfocused: bool,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self {
            enabled: true,
            pending_replies: true,
            browser_handoffs: true,
            finished_runs: true,
            only_when_unfocused: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopPreferences {
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub send_on_enter: bool,
    #[serde(default)]
    pub notifications: NotificationPrefs,
}

impl Default for DesktopPreferences {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            theme: default_theme(),
            send_on_enter: true,
            notifications: NotificationPrefs::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConfig {
    pub profiles: Vec<ConnectionProfile>,
    pub active_profile_id: String,
    #[serde(default)]
    pub preferences: DesktopPreferences,
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            profiles: vec![
                ConnectionProfile {
                    id: "local-wsl".to_string(),
                    name: "Local WSL Prod".to_string(),
                    base_url: "http://127.0.0.1:4180".to_string(),
                    studio_url: None,
                    bearer_token: None,
                    device_id: None,
                    device_label: None,
                    kind: ConnectionKind::Local,
                    last_connected_at: None,
                },
                ConnectionProfile {
                    id: "arch-peer".to_string(),
                    name: "Arch Linux Peer".to_string(),
                    base_url: "http://127.0.0.1:4181".to_string(),
                    studio_url: None,
                    bearer_token: None,
                    device_id: None,
                    device_label: None,
                    kind: ConnectionKind::Peer,
                    last_connected_at: None,
                },
            ],
            active_profile_id: "local-wsl".to_string(),
            preferences: DesktopPreferences::default(),
        }
    }
}

impl DesktopConfig {
    pub fn ensure_valid(&mut self) {
        if self.profiles.is_empty() {
            *self = Self::default();
            return;
        }
        if !self.profiles.iter().any(|p| p.id == self.active_profile_id) {
            self.active_profile_id = self.profiles[0].id.clone();
        }
        if self.preferences.theme != "dark" && self.preferences.theme != "light" {
            self.preferences.theme = "dark".to_string();
        }
    }

    pub fn active_profile(&self) -> Option<&ConnectionProfile> {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_profile_id)
            .or_else(|| self.profiles.first())
    }

    pub fn public_profiles(&self) -> Vec<PublicConnectionProfile> {
        self.profiles.iter().map(PublicConnectionProfile::from).collect()
    }

    pub fn upsert_profile(&mut self, mut profile: ConnectionProfile) -> ConnectionProfile {
        if profile.id.trim().is_empty() {
            profile.id = format!("conn-{}", &Uuid::new_v4().simple().to_string()[..8]);
        }
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            // Preserve existing bearer_token if the caller passed None while editing URL/name
            if profile.bearer_token.is_none() && existing.base_url == profile.base_url {
                profile.bearer_token = existing.bearer_token.clone();
                if profile.device_id.is_none() {
                    profile.device_id = existing.device_id.clone();
                }
                if profile.device_label.is_none() {
                    profile.device_label = existing.device_label.clone();
                }
            }
            if profile.studio_url.is_none() && existing.base_url == profile.base_url {
                profile.studio_url = existing.studio_url.clone();
            }
            *existing = profile.clone();
        } else {
            self.profiles.push(profile.clone());
        }
        self.ensure_valid();
        profile
    }

    pub fn delete_profile(&mut self, id: &str) -> Result<(), String> {
        if self.profiles.len() <= 1 {
            return Err("At least one connection profile must remain configured.".to_string());
        }
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        if self.profiles.len() == before {
            return Err(format!("Connection profile '{id}' not found."));
        }
        self.ensure_valid();
        Ok(())
    }

    pub fn set_active_profile(&mut self, id: &str) -> Result<ConnectionProfile, String> {
        let Some(found) = self.profiles.iter().find(|p| p.id == id).cloned() else {
            return Err(format!("Connection profile '{id}' not found."));
        };
        self.active_profile_id = found.id.clone();
        Ok(found)
    }

    pub fn find_by_url(&self, normalized_url: &str) -> Option<&ConnectionProfile> {
        self.profiles
            .iter()
            .find(|p| p.base_url.trim_end_matches('/') == normalized_url.trim_end_matches('/'))
    }
}

pub fn normalize_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("Daemon URL cannot be empty.".to_string());
    }
    if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
        return Err("Daemon URL must start with http:// or https://".to_string());
    }
    if trimmed.len() <= 8 {
        return Err("Daemon URL is missing a hostname.".to_string());
    }
    Ok(trimmed.to_string())
}

/// Resolve the Iso Studio browser URL for a connection profile.
///
/// Uses an explicit `studio_url` override when configured; otherwise derives
/// `<scheme>://<host>:4177/` from the daemon's `base_url` (falling back to
/// `http://127.0.0.1:4177/`). Optional `view` and `project_id` query parameters
/// are appended cleanly for deep-linking straight to a project or Studio view.
pub fn resolve_studio_url(
    base_url: &str,
    studio_url_override: Option<&str>,
    view: Option<&str>,
    project_id: Option<&str>,
) -> String {
    let mut url = studio_url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| {
            let candidate = if raw.starts_with("http://") || raw.starts_with("https://") {
                raw.to_string()
            } else {
                format!("http://{raw}")
            };
            reqwest::Url::parse(&candidate).ok()
        })
        .unwrap_or_else(|| {
            let mut derived = reqwest::Url::parse(base_url.trim())
                .ok()
                .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
                .unwrap_or_else(|| {
                    reqwest::Url::parse(&format!("http://127.0.0.1:{DEFAULT_ISO_STUDIO_PORT}/"))
                        .expect("default studio URL is valid")
                });
            let _ = derived.set_port(Some(DEFAULT_ISO_STUDIO_PORT));
            derived.set_path("/");
            derived.set_query(None);
            derived.set_fragment(None);
            derived
        });

    let clean_view = view.map(str::trim).filter(|s| !s.is_empty());
    let clean_project = project_id.map(str::trim).filter(|s| !s.is_empty());
    if clean_view.is_some() || clean_project.is_some() {
        let mut pairs = url.query_pairs_mut();
        if let Some(v) = clean_view {
            pairs.append_pair("view", v);
        }
        if let Some(p) = clean_project {
            pairs.append_pair("project", p);
        }
    }

    url.to_string()
}

pub fn config_file_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("ANVIL_DESKTOP_CONFIG")
        && !override_path.trim().is_empty()
    {
        return PathBuf::from(override_path.trim());
    }
    if let Some(dirs) = ProjectDirs::from("io", "HazyForge", "AnvilAgentsDesktop") {
        return dirs.config_dir().join("config.json");
    }
    let home = std::env::var("HOME")
        .or_else(|_| std::env::var("USERPROFILE"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(home)
        .join(".config")
        .join("anvil-agents-desktop")
        .join("config.json")
}

pub fn load_config() -> DesktopConfig {
    load_config_from(&config_file_path())
}

pub fn load_config_from(path: &Path) -> DesktopConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        let mut cfg = DesktopConfig::default();
        cfg.ensure_valid();
        let _ = save_config_to(path, &cfg);
        return cfg;
    };
    match serde_json::from_str::<DesktopConfig>(&raw) {
        Ok(mut cfg) => {
            cfg.ensure_valid();
            cfg
        }
        Err(_) => {
            let mut cfg = DesktopConfig::default();
            cfg.ensure_valid();
            cfg
        }
    }
}

pub fn save_config(cfg: &DesktopConfig) -> Result<(), String> {
    save_config_to(&config_file_path(), cfg)
}

pub fn save_config_to(path: &Path, cfg: &DesktopConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create config dir {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| format!("serialize desktop config: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, json.as_bytes())
        .map_err(|e| format!("write temp config {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path)
        .map_err(|e| format!("replace config {}: {e}", path.display()))?;
    Ok(())
}

fn default_true() -> bool {
    true
}

fn default_theme() -> String {
    "dark".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_profile_never_exposes_token() {
        let profile = ConnectionProfile {
            id: "netbird-1".into(),
            name: "NetBird Home".into(),
            base_url: "http://100.64.0.10:4180".into(),
            studio_url: None,
            bearer_token: Some("secret-token-xyz".into()),
            device_id: Some("dev-1".into()),
            device_label: Some("Windows Desktop".into()),
            kind: ConnectionKind::Remote,
            last_connected_at: None,
        };
        let pub_view = PublicConnectionProfile::from(&profile);
        let serialized = serde_json::to_string(&pub_view).unwrap();
        assert!(!serialized.contains("secret-token-xyz"));
        assert!(pub_view.has_token);
        assert_eq!(pub_view.resolved_studio_url, "http://100.64.0.10:4177/");
    }

    #[test]
    fn resolve_studio_url_derives_host_port_4177_supports_override_and_deep_links() {
        assert_eq!(
            resolve_studio_url("http://127.0.0.1:4180", None, None, None),
            "http://127.0.0.1:4177/"
        );
        assert_eq!(
            resolve_studio_url("http://127.0.0.1:4181", None, Some("factory"), Some("hazy-trade")),
            "http://127.0.0.1:4177/?view=factory&project=hazy-trade"
        );
        assert_eq!(
            resolve_studio_url("https://anvil.example.com:4180/api", None, None, None),
            "https://anvil.example.com:4177/"
        );
        assert_eq!(
            resolve_studio_url(
                "http://127.0.0.1:4180",
                Some("http://100.64.0.5:5177"),
                None,
                Some("anvil-agents"),
            ),
            "http://100.64.0.5:5177/?project=anvil-agents"
        );
    }

    #[test]
    fn config_round_trip_and_profile_preservation() {
        let dir = std::env::temp_dir().join(format!("anvil-desk-cfg-{}", Uuid::new_v4()));
        let path = dir.join("config.json");
        let mut cfg = DesktopConfig::default();
        cfg.upsert_profile(ConnectionProfile {
            id: "remote-1".into(),
            name: "Office".into(),
            base_url: "https://anvil.example.com".into(),
            studio_url: None,
            bearer_token: Some("tok-123".into()),
            device_id: Some("d1".into()),
            device_label: Some("Laptop".into()),
            kind: ConnectionKind::Remote,
            last_connected_at: None,
        });
        // Renaming same URL preserves existing bearer token
        cfg.upsert_profile(ConnectionProfile {
            id: "remote-1".into(),
            name: "Office Renamed".into(),
            base_url: "https://anvil.example.com".into(),
            studio_url: None,
            bearer_token: None,
            device_id: None,
            device_label: None,
            kind: ConnectionKind::Remote,
            last_connected_at: None,
        });
        save_config_to(&path, &cfg).unwrap();
        let loaded = load_config_from(&path);
        let found = loaded.profiles.iter().find(|p| p.id == "remote-1").unwrap();
        assert_eq!(found.name, "Office Renamed");
        assert_eq!(found.bearer_token.as_deref(), Some("tok-123"));
        let _ = fs::remove_dir_all(&dir);
    }
}
