//! Provider configuration.
//!
//! Resolution order (highest priority first):
//!   1. Environment variable
//!   2. `provider.toml` in the working directory
//!   3. Hardcoded default
//!
//! Required (env or `provider.toml`):
//!   PROVIDER_ID              – unique provider identifier registered in the farm
//!
//! Optional:
//!   DEVICE_FARM_URL          – API base URL                  (default: http://localhost:3000)
//!   POLL_INTERVAL_SECS       – adb poll interval in seconds  (default: 5)
//!   HEARTBEAT_INTERVAL_SECS  – heartbeat POST interval        (default: 30)

use std::time::Duration;

use serde::Deserialize;
use tracing::warn;

/// Contents of `provider.toml` — all fields are optional.
#[derive(Debug, Default, Deserialize)]
struct FileConfig {
    provider_id: Option<String>,
    device_farm_url: Option<String>,
    poll_interval_secs: Option<u64>,
    heartbeat_interval_secs: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Config {
    /// The provider's unique identifier — must match a registered provider in the farm.
    pub provider_id: String,

    /// Root URL of the Device Farm API (no trailing slash).
    pub api_base_url: String,

    /// How often to run `adb devices` to detect status changes.
    pub poll_interval: Duration,

    /// How often to POST a heartbeat to the farm.
    pub heartbeat_interval: Duration,
}

impl Config {
    /// Load configuration using the resolution order: env var → `provider.toml` → default.
    /// Returns `Err` if `provider_id` is missing from both sources.
    pub fn from_env() -> Result<Self, String> {
        let file = load_file_config();

        // ── provider_id (required) ────────────────────────────────────────
        let provider_id = std::env::var("PROVIDER_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or(file.provider_id)
            .ok_or_else(|| {
                "provider_id is required — set the PROVIDER_ID environment variable \
                 or add `provider_id = \"...\"` to provider.toml"
                    .to_string()
            })?;

        if provider_id.trim().is_empty() {
            return Err("provider_id must not be empty".to_string());
        }

        // ── api_base_url ──────────────────────────────────────────────────
        let api_base_url = std::env::var("DEVICE_FARM_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or(file.device_farm_url)
            .unwrap_or_else(|| "http://localhost:3000".to_string())
            .trim_end_matches('/')
            .to_string();

        // ── poll_interval_secs ────────────────────────────────────────────
        let poll_interval_secs = std::env::var("POLL_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .or(file.poll_interval_secs)
            .unwrap_or(5);

        // ── heartbeat_interval_secs ───────────────────────────────────────
        let heartbeat_interval_secs = std::env::var("HEARTBEAT_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .or(file.heartbeat_interval_secs)
            .unwrap_or(30);

        Ok(Config {
            provider_id,
            api_base_url,
            poll_interval: Duration::from_secs(poll_interval_secs),
            heartbeat_interval: Duration::from_secs(heartbeat_interval_secs),
        })
    }
}

/// Try to read and parse `provider.toml` from the working directory.
/// Silent if the file is absent; warns on read or parse errors.
fn load_file_config() -> FileConfig {
    let content = match std::fs::read_to_string("provider.toml") {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return FileConfig::default(),
        Err(e) => {
            warn!(error = %e, "Could not read provider.toml — using defaults");
            return FileConfig::default();
        }
    };

    match toml::from_str::<FileConfig>(&content) {
        Ok(cfg) => cfg,
        Err(e) => {
            warn!(error = %e, "Failed to parse provider.toml — using defaults");
            FileConfig::default()
        }
    }
}
