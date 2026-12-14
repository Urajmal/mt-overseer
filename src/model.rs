//! Clients and their devices, saved as JSON in %APPDATA%\mt-overseer\clients.json.
//! Passwords are NOT stored here: see `secrets.rs`.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    /// Host name or IP address of the router.
    pub host: String,
    /// `None` means the default port for the protocol (443 / 80).
    pub port: Option<u16>,
    /// Encrypted: REST over HTTPS (`www-ssl`) or API-SSL (`api-ssl`).
    pub https: bool,
    /// false = REST API (RouterOS v7 only), true = binary API (v6 and v7).
    #[serde(default)]
    pub api: bool,
    pub username: String,
    /// Free-text note on how the device is reached, e.g. "WireGuard" or "Public IP".
    #[serde(default)]
    pub connection: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proto {
    Http,
    Https,
    Api,
    ApiSsl,
}

impl Proto {
    pub const ALL: [Proto; 4] = [Proto::Https, Proto::Http, Proto::ApiSsl, Proto::Api];

    pub fn label(self) -> &'static str {
        match self {
            Proto::Http => "HTTP: REST (www), v7",
            Proto::Https => "HTTPS: REST (www-ssl), v7",
            Proto::Api => "API (8728), v6 + v7",
            Proto::ApiSsl => "API-SSL (8729), v6 + v7",
        }
    }
}

impl Device {
    pub fn new() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            host: String::new(),
            port: None,
            https: true,
            api: false,
            username: "admin".into(),
            connection: String::new(),
        }
    }

    pub fn proto(&self) -> Proto {
        match (self.api, self.https) {
            (false, false) => Proto::Http,
            (false, true) => Proto::Https,
            (true, false) => Proto::Api,
            (true, true) => Proto::ApiSsl,
        }
    }

    pub fn set_proto(&mut self, p: Proto) {
        self.api = matches!(p, Proto::Api | Proto::ApiSsl);
        self.https = matches!(p, Proto::Https | Proto::ApiSsl);
    }

    pub fn default_port(&self) -> u16 {
        match self.proto() {
            Proto::Http => 80,
            Proto::Https => 443,
            Proto::Api => 8728,
            Proto::ApiSsl => 8729,
        }
    }

    /// For showing in the UI, e.g. `api-ssl://203.0.113.5:8729`.
    pub fn display_addr(&self) -> String {
        let scheme = match self.proto() {
            Proto::Http => "http",
            Proto::Https => "https",
            Proto::Api => "api",
            Proto::ApiSsl => "api-ssl",
        };
        match self.port {
            Some(p) => format!("{scheme}://{}:{p}", self.host),
            None => format!("{scheme}://{}", self.host),
        }
    }

    /// REST base URL.
    pub fn base_url(&self) -> String {
        let scheme = if self.https { "https" } else { "http" };
        match self.port {
            Some(p) => format!("{scheme}://{}:{p}", self.host),
            None => format!("{scheme}://{}", self.host),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Client {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub devices: Vec<Device>,
}

impl Client {
    pub fn new(name: String) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            devices: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub clients: Vec<Client>,
    /// Full path to winbox.exe / WinBox.exe; empty = find it automatically.
    #[serde(default)]
    pub winbox_path: String,
    /// Check GitHub for a newer app version at start-up.
    #[serde(default = "yes")]
    pub auto_update_check: bool,
    /// Values of the Basic tab.
    #[serde(default)]
    pub basic: BasicPreset,
}

/// Basic tab settings, remembered between runs. The preset user's password is kept in
/// Windows Credential Manager (`secrets::BASIC_USER_KEY`), never here.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BasicPreset {
    pub ntp1: String,
    pub ntp2: String,
    pub cloud_enable: bool,
    pub cloud_interval: String,
    /// IP services to disable, with their tick state.
    pub services: Vec<(String, bool)>,
    pub log_lines: u32,
    pub user_name: String,
}

impl Default for BasicPreset {
    fn default() -> Self {
        let svc = |n: &str, off: bool| (n.to_string(), off);
        Self {
            ntp1: "ntp1.arnes.si".into(),
            ntp2: "ntp2.arnes.si".into(),
            cloud_enable: true,
            cloud_interval: "5m".into(),
            services: vec![
                svc("api", true),
                svc("api-ssl", true),
                svc("www", true),
                svc("telnet", true),
                svc("ftp", true),
                svc("ssh", false),
                svc("www-ssl", false),
            ],
            log_lines: 1000,
            user_name: String::new(),
        }
    }
}

fn yes() -> bool {
    true
}

impl Default for Store {
    fn default() -> Self {
        Store { clients: Vec::new(), winbox_path: String::new(), auto_update_check: true, basic: BasicPreset::default() }
    }
}

impl Store {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("mt-overseer")
            .join("clients.json")
    }

    pub fn load() -> Result<Self, String> {
        let path = Self::path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        serde_json::from_str(&text).map_err(|e| format!("Could not parse {}: {e}", path.display()))
    }

    /// Writes to a temp file first, then renames, so a crash never leaves a half-written file.
    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }
}

/// Last update-check result per device id, saved in %APPDATA%\mt-overseer\updates.json.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpdateCheck {
    /// Unix seconds.
    pub checked_at: u64,
    pub result: Result<crate::routeros::UpdateInfo, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupRecord {
    /// Unix seconds.
    pub at: u64,
    pub path: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct UpdateCache {
    #[serde(default)]
    pub devices: std::collections::HashMap<String, UpdateCheck>,
    /// Last downloaded `.backup` per device id.
    #[serde(default)]
    pub backups: std::collections::HashMap<String, BackupRecord>,
}

impl UpdateCache {
    fn path() -> PathBuf {
        Store::path().with_file_name("updates.json")
    }

    /// A missing or broken cache is just empty: it only holds check results.
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
