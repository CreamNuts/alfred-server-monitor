use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub const DEFAULT_IDLE_TTL_SECS: u64 = 3600;
pub const DEFAULT_POLL_INTERVAL_SECS: f64 = 2.5;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LayoutMode {
    #[default]
    Optimal,
    Priority,
}

impl LayoutMode {
    pub fn label(self) -> &'static str {
        match self {
            LayoutMode::Optimal => "Optimal",
            LayoutMode::Priority => "Priority",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            LayoutMode::Optimal => LayoutMode::Priority,
            LayoutMode::Priority => LayoutMode::Optimal,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub selected_hosts: Vec<String>,
    #[serde(default)]
    pub layout_mode: LayoutMode,
    #[serde(default)]
    pub ssh_hidden_hosts: Vec<String>,
    #[serde(default)]
    pub ssh_pinned_hosts: Vec<String>,
    #[serde(default)]
    pub ssh_recent_hosts: Vec<String>,
    #[serde(default = "default_idle_ttl")]
    pub idle_ttl_secs: u64,
    #[serde(default = "default_poll_interval")]
    pub poll_interval_secs: f64,
    #[serde(default = "default_connect_timeout")]
    pub connect_timeout_secs: u64,
}

fn default_idle_ttl() -> u64 {
    DEFAULT_IDLE_TTL_SECS
}

fn default_poll_interval() -> f64 {
    DEFAULT_POLL_INTERVAL_SECS
}

fn default_connect_timeout() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_SECS
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            selected_hosts: Vec::new(),
            layout_mode: LayoutMode::Optimal,
            ssh_hidden_hosts: Vec::new(),
            ssh_pinned_hosts: Vec::new(),
            ssh_recent_hosts: Vec::new(),
            idle_ttl_secs: DEFAULT_IDLE_TTL_SECS,
            poll_interval_secs: DEFAULT_POLL_INTERVAL_SECS,
            connect_timeout_secs: DEFAULT_CONNECT_TIMEOUT_SECS,
        }
    }
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .context("HOME environment variable is not set")
}

pub fn config_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join(".config").join("alfred-server-monitor"))
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.json"))
}

/// Short path under `$HOME/.cache/srvmon` so macOS 104-byte Unix socket limit
/// is comfortably respected even with OpenSSH `%C` (40-char hash) ControlPath.
pub fn runtime_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join(".cache").join("srvmon"))
}

pub fn socket_path() -> Result<PathBuf> {
    Ok(runtime_dir()?.join("daemon.sock"))
}

pub fn control_dir() -> Result<PathBuf> {
    Ok(runtime_dir()?.join("cm"))
}

pub fn ui_tab_state_path() -> Result<PathBuf> {
    Ok(runtime_dir()?.join("ui_tab_state"))
}

/// Atomically records the active Alfred UI tab + monotonic-ish nanosecond epoch so an in-flight
/// `ui-pulse` from a previous tab can never overwrite a newly activated tab.
pub fn record_ui_tab_state(tab: &str) -> u128 {
    let epoch = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    if let Ok(path) = ui_tab_state_path() {
        let payload = format!("{}\n{}\n", tab.trim().to_ascii_lowercase(), epoch);
        let _ = write_private_file(&path, payload.as_bytes());
    }
    epoch
}

pub fn read_ui_tab_state() -> Option<(String, u128)> {
    let path = ui_tab_state_path().ok()?;
    let raw = fs::read_to_string(path).ok()?;
    let mut lines = raw.lines();
    let tab = lines.next()?.trim().to_ascii_lowercase();
    let epoch = lines.next()?.trim().parse::<u128>().ok()?;
    Some((tab, epoch))
}

pub fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("failed to create {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("failed to chmod 0700 {}", path.display()))?;
    Ok(())
}

pub fn write_private_file(path: &Path, content: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, content).with_context(|| format!("failed to write {}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("failed to chmod 0600 {}", tmp.display()))?;
    fs::rename(&tmp, path)
        .with_context(|| format!("failed to move {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

impl AppConfig {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let mut cfg: Self = serde_json::from_str(&raw)
            .with_context(|| format!("invalid JSON in {}", path.display()))?;
        cfg.dedup_hosts();
        Ok(cfg)
    }

    pub fn save(&self) -> Result<()> {
        let path = config_path()?;
        let data = serde_json::to_vec_pretty(self)?;
        write_private_file(&path, &data)
    }

    pub fn dedup_hosts(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.selected_hosts.retain(|h| seen.insert(h.clone()));
    }

    pub fn toggle_host(&mut self, host: &str) -> bool {
        if let Some(pos) = self.selected_hosts.iter().position(|h| h == host) {
            self.selected_hosts.remove(pos);
            false
        } else {
            self.selected_hosts.push(host.to_string());
            true
        }
    }

    pub fn enable_host(&mut self, host: &str) {
        if !self.selected_hosts.iter().any(|h| h == host) {
            self.selected_hosts.push(host.to_string());
        }
    }

    pub fn is_selected(&self, host: &str) -> bool {
        self.selected_hosts.iter().any(|h| h == host)
    }

    pub fn priority_index(&self, host: &str) -> Option<usize> {
        self.selected_hosts.iter().position(|h| h == host)
    }

    pub fn move_host(&mut self, host: &str, delta: isize) -> bool {
        let Some(pos) = self.selected_hosts.iter().position(|h| h == host) else {
            return false;
        };
        let target = pos as isize + delta;
        if target < 0 || target >= self.selected_hosts.len() as isize {
            return false;
        }
        let item = self.selected_hosts.remove(pos);
        self.selected_hosts.insert(target as usize, item);
        true
    }

    pub fn is_ssh_hidden(&self, host: &str) -> bool {
        self.ssh_hidden_hosts.iter().any(|h| h == host)
    }

    pub fn hide_ssh_host(&mut self, host: &str) {
        if !self.is_ssh_hidden(host) {
            self.ssh_hidden_hosts.push(host.to_string());
        }
        self.ssh_pinned_hosts.retain(|h| h != host);
    }

    pub fn toggle_ssh_hidden(&mut self, host: &str) -> bool {
        if let Some(pos) = self.ssh_hidden_hosts.iter().position(|h| h == host) {
            self.ssh_hidden_hosts.remove(pos);
            false
        } else {
            self.ssh_hidden_hosts.push(host.to_string());
            self.ssh_pinned_hosts.retain(|h| h != host);
            true
        }
    }

    pub fn is_ssh_pinned(&self, host: &str) -> bool {
        self.ssh_pinned_hosts.iter().any(|h| h == host)
    }

    pub fn toggle_ssh_pinned(&mut self, host: &str) -> bool {
        if let Some(pos) = self.ssh_pinned_hosts.iter().position(|h| h == host) {
            self.ssh_pinned_hosts.remove(pos);
            false
        } else {
            self.ssh_hidden_hosts.retain(|h| h != host);
            self.ssh_pinned_hosts.push(host.to_string());
            true
        }
    }

    pub fn record_ssh_recent(&mut self, host: &str) {
        self.ssh_recent_hosts.retain(|h| h != host);
        self.ssh_recent_hosts.insert(0, host.to_string());
        self.ssh_recent_hosts.truncate(24);
    }

    pub fn rename_host(&mut self, old_alias: &str, new_alias: &str) -> bool {
        if old_alias == new_alias {
            return false;
        }
        let mut changed = false;
        for list in [
            &mut self.selected_hosts,
            &mut self.ssh_hidden_hosts,
            &mut self.ssh_pinned_hosts,
            &mut self.ssh_recent_hosts,
        ] {
            for item in list.iter_mut() {
                if item == old_alias {
                    *item = new_alias.to_string();
                    changed = true;
                }
            }
            let mut seen = std::collections::HashSet::new();
            list.retain(|h| seen.insert(h.clone()));
        }
        changed
    }
}
