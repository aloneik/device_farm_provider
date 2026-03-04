//! Provider configuration loaded from environment variables.
//!
//! Required:
//!   PROVIDER_ID          – unique provider identifier registered in the farm
//!
//! Optional:
//!   DEVICE_FARM_URL      – API base URL        (default: http://localhost:3000)
//!   POLL_INTERVAL_SECS   – adb poll interval   (default: 5)

use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Config {
    /// The provider's unique identifier — must match a registered provider in the farm.
    pub provider_id: String,

    /// Root URL of the Device Farm API (no trailing slash).
    pub api_base_url: String,

    /// How often to run `adb devices` to detect status changes.
    pub poll_interval: Duration,
}

impl Config {
    /// Load configuration from environment variables.
    /// Returns `Err` if any required variable is missing or invalid.
    pub fn from_env() -> Result<Self, String> {
        let provider_id = std::env::var("PROVIDER_ID").map_err(|_| {
            "PROVIDER_ID environment variable is required (e.g. export PROVIDER_ID=lab-east)"
                .to_string()
        })?;

        if provider_id.trim().is_empty() {
            return Err("PROVIDER_ID must not be empty".to_string());
        }

        let api_base_url = std::env::var("DEVICE_FARM_URL")
            .unwrap_or_else(|_| "http://localhost:3000".to_string())
            .trim_end_matches('/')
            .to_string();

        let poll_interval_secs = std::env::var("POLL_INTERVAL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(5);

        Ok(Config {
            provider_id,
            api_base_url,
            poll_interval: Duration::from_secs(poll_interval_secs),
        })
    }
}
