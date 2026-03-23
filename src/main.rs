//! Device Farm Provider — entry point.
//!
//! Discovers locally connected Android devices via `adb devices`, tracks their
//! status, and reports changes to a Device Farm API via SSE + REST.
//!
//! Environment variables (see src/config.rs for full list):
//!   PROVIDER_ID          – required: unique provider id registered in the farm
//!   DEVICE_FARM_URL      – API base URL (default: http://localhost:3000)
//!   POLL_INTERVAL_SECS   – adb poll interval in seconds (default: 5)

mod api_client;
mod config;
mod discovery;
mod models;
mod provider;

use tracing::error;

use config::Config;
use provider::Provider;

#[tokio::main]
async fn main() {
    // Load .env if present (silently ignore if file doesn't exist).
    dotenvy::dotenv().ok();

    // Structured, compact key=value logging with timestamps.
    tracing_subscriber::fmt()
        .with_target(false)
        .with_thread_ids(false)
        .compact()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let config = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "Configuration error — cannot start");
            std::process::exit(1);
        }
    };

    Provider::new(config).run().await;
}
