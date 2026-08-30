//! Configuration: `~/.config/agentdeck/config.toml` with sensible defaults.

use crate::model::HarnessKind;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
#[derive(Default)]
pub struct HarnessConfig {
    pub command: String,
    pub args: Vec<String>,
    /// Extra session roots to scan, in addition to the default ones.
    pub session_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct PriceConfig {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl Default for PriceConfig {
    fn default() -> Self {
        PriceConfig { input: 0.0, output: 0.0, cache_read: None, cache_write: None }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Max sessions listed in the deck (most recent first).
    pub recent_limit: usize,
    /// Sessions whose transcript changed within this many seconds are shown as live.
    pub live_window_secs: i64,
    /// Key that returns from an attached harness to the deck. One of:
    /// "ctrl-\\", "ctrl-]", "ctrl-q", "ctrl-g", "ctrl-^", "f12" ...
    pub detach_key: String,
    pub claude: HarnessConfig,
    pub codex: HarnessConfig,
    pub pi: HarnessConfig,
    pub custom: HarnessConfig,
    pub pricing: HashMap<String, PriceConfig>,
    /// Scrollback lines kept per managed instance.
    pub scrollback: usize,
    /// Render prompts / replies in the preview as Markdown (toggle with `m`).
    pub markdown: bool,
    /// What Enter opens for a live instance: "overlay" (popup box) or "full" (whole screen).
    pub attach_mode: String,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            recent_limit: 60,
            live_window_secs: 120,
            detach_key: "ctrl-\\".into(),
            claude: HarnessConfig { command: "claude".into(), ..Default::default() },
            codex: HarnessConfig { command: "codex".into(), ..Default::default() },
            pi: HarnessConfig { command: "pi".into(), ..Default::default() },
            custom: HarnessConfig { command: std::env::var("SHELL").unwrap_or_else(|_| "sh".into()), ..Default::default() },
            pricing: HashMap::new(),
            scrollback: 5000,
            markdown: true,
            attach_mode: "overlay".into(),
        }
    }
}

impl Config {
    pub fn config_dir() -> PathBuf {
        dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("agentdeck")
    }
    pub fn data_dir() -> PathBuf {
        let d = dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("agentdeck");
        let _ = std::fs::create_dir_all(&d);
        d
    }
    /// Unix sockets are limited to ~104 bytes on macOS, so keep this short.
    pub fn socket_path() -> PathBuf {
        if let Ok(p) = std::env::var("AGENTDECK_SOCK") {
            return PathBuf::from(p);
        }
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        let dir = PathBuf::from(format!("/tmp/agentdeck-{user}"));
        if std::fs::create_dir_all(&dir).is_ok() {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        }
        dir.join("default.sock")
    }
    pub fn db_path() -> PathBuf {
        Self::data_dir().join("agentdeck.db")
    }
    pub fn daemon_log_path() -> PathBuf {
        Self::data_dir().join("daemon.log")
    }

    pub fn load() -> Config {
        let p = Self::config_dir().join("config.toml");
        let cfg = match std::fs::read_to_string(&p) {
            Ok(s) => match toml::from_str::<Config>(&s) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("agentdeck: bad config {}: {e}", p.display());
                    Config::default()
                }
            },
            Err(_) => Config::default(),
        };
        let mut prices = HashMap::new();
        for (k, v) in &cfg.pricing {
            prices.insert(
                k.to_ascii_lowercase(),
                crate::pricing::Price {
                    input: v.input,
                    output: v.output,
                    cache_read: v.cache_read.unwrap_or(v.input * 0.1),
                    cache_write: v.cache_write.unwrap_or(v.input * 1.25),
                },
            );
        }
        crate::pricing::set_overrides(prices);
        cfg
    }

    pub fn harness(&self, k: HarnessKind) -> &HarnessConfig {
        match k {
            HarnessKind::Claude => &self.claude,
            HarnessKind::Codex => &self.codex,
            HarnessKind::Pi => &self.pi,
            HarnessKind::Custom => &self.custom,
        }
    }

    pub fn home() -> PathBuf {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from("/"))
    }
}
