//! HTTP and SSE client for the Device Farm API.
//!
//! Responsibilities:
//!   - `ApiClient::register_device` — POST /providers/{id}/devices/{serial}/register
//!   - `ApiClient::report_status`   — PUT /devices/{serial}/status with retry/backoff
//!   - `ApiClient::connect_sse`     — GET /providers/{id}/connect, parse SSE events,
//!                                    forward them through a channel

use std::time::Duration;

use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::Client;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::models::inbound::{DeviceEvent, ProviderDeviceConfig};
use crate::models::internal::DeviceStatus;
use crate::models::outbound::{RegisterPayload, StatusPayload};

// ─── Events that flow from the SSE stream to the provider ────────────────────

/// Parsed events received on the `/providers/{id}/connect` SSE stream.
#[derive(Debug)]
pub enum ProviderEvent {
    /// First event on connect — list of enabled serials this provider should manage.
    Config(Vec<ProviderDeviceConfig>),
    /// Broadcast whenever any device in the farm changes status.
    DeviceStatus(DeviceEvent),
}

// ─── Errors ──────────────────────────────────────────────────────────────────

/// Errors that can occur when talking to the Device Farm API.
#[derive(Debug)]
pub enum ApiError {
    /// 404 on `GET /providers/{id}/connect` or on register — provider ID unknown.
    /// This is a fatal configuration error; the operator must fix the ID.
    UnknownProvider,
    /// Transient network or server error that may succeed after a retry.
    Transient(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ApiError::UnknownProvider => write!(f, "provider ID not found in farm (404)"),
            ApiError::Transient(msg) => write!(f, "transient error: {msg}"),
        }
    }
}

/// Outcome of a single `register_device` call.
#[derive(Debug)]
pub enum RegisterResult {
    /// Device registered (or re-registered) successfully — now Available in the DB.
    Registered,
    /// 403 — this serial is not enabled for this provider. Skip it; do not retry.
    NotEnabled,
    /// 404 — provider ID is unknown. Fatal configuration error.
    UnknownProvider,
}

// ─── Client ──────────────────────────────────────────────────────────────────

pub struct ApiClient {
    /// Short-lived request client (has a per-request timeout).
    http: Client,
    /// Long-lived streaming client (no timeout — SSE never "finishes").
    sse: Client,
    pub api_base_url: String,
}

impl ApiClient {
    pub fn new(api_base_url: String) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("Failed to build HTTP client");

        let sse = Client::builder()
            .build()
            .expect("Failed to build SSE client");

        Self { http, sse, api_base_url }
    }

    // ─── Device registration ──────────────────────────────────────────────

    /// Register a locally discovered device with the backend.
    ///
    /// `POST /providers/{provider_id}/devices/{serial}/register`
    /// Body: `{ "model": "...", "os_version": "..." }`
    ///
    /// Re-registration is idempotent — the backend resets status to Available.
    ///
    /// Retries on transient (5xx / network) errors with exponential back-off.
    /// Returns immediately (no retry) on `403` or `404`.
    pub async fn register_device(
        &self,
        provider_id: &str,
        serial: &str,
        model: &str,
        os_version: &str,
        name: &str,
    ) -> RegisterResult {
        let url = format!(
            "{}/providers/{}/devices/{}/register",
            self.api_base_url, provider_id, serial
        );
        let payload = RegisterPayload {
            name: name.to_string(),
            model: model.to_string(),
            os_version: os_version.to_string(),
        };

        const MAX_ATTEMPTS: u32 = 4;
        let mut backoff = Duration::from_millis(500);

        for attempt in 1..=MAX_ATTEMPTS {
            match self.http.post(&url).json(&payload).send().await {
                Ok(resp) => {
                    match resp.status().as_u16() {
                        200..=299 => {
                            info!(%serial, %model, %os_version, "Device registered successfully");
                            return RegisterResult::Registered;
                        }
                        403 => {
                            warn!(%serial, "Serial not enabled for this provider (403) — skipping");
                            return RegisterResult::NotEnabled;
                        }
                        404 => {
                            return RegisterResult::UnknownProvider;
                        }
                        code => {
                            if attempt < MAX_ATTEMPTS {
                                warn!(%serial, code, attempt, "Transient register error, retrying in {backoff:?}");
                                tokio::time::sleep(backoff).await;
                                backoff *= 2;
                            } else {
                                warn!(%serial, code, "Register failed after {MAX_ATTEMPTS} attempts, will retry later");
                                // Treat as transient — caller can retry on next poll cycle.
                                return RegisterResult::NotEnabled;
                            }
                        }
                    }
                }
                Err(e) => {
                    if attempt < MAX_ATTEMPTS {
                        warn!(%serial, error = %e, attempt, "Network error on register, retrying in {backoff:?}");
                        tokio::time::sleep(backoff).await;
                        backoff *= 2;
                    } else {
                        warn!(%serial, error = %e, "Register network error after {MAX_ATTEMPTS} attempts");
                        return RegisterResult::NotEnabled;
                    }
                }
            }
        }

        RegisterResult::NotEnabled
    }

    // ─── Status reporting ─────────────────────────────────────────────────

    /// Report a single device's status via `PUT /devices/{serial}/status`.
    ///
    /// Retries transient HTTP/network errors with exponential back-off
    /// (up to `MAX_ATTEMPTS` tries: 500 ms → 1 s → 2 s → 4 s).
    ///
    /// Returns `Ok(())` on success.
    /// Returns `Err(msg)` containing `"404"` when the device is not yet in the DB —
    /// the caller should not update its last-reported state (will retry after registration).
    pub async fn report_status(&self, serial: &str, status: &DeviceStatus) -> Result<(), String> {
        let url = format!("{}/devices/{}/status", self.api_base_url, serial);
        let payload = StatusPayload { status: status.clone() };

        const MAX_ATTEMPTS: u32 = 4;
        let mut backoff = Duration::from_millis(500);

        for attempt in 1..=MAX_ATTEMPTS {
            match self.http.put(&url).json(&payload).send().await {
                Ok(resp) => {
                    let code = resp.status();

                    if code.is_success() {
                        return Ok(());
                    }

                    if code.as_u16() == 404 {
                        // Device not registered yet — log and skip, no retry.
                        return Err(format!(
                            "404 — serial '{serial}' is not registered \
                             (not yet registered or wrong provider ID)"
                        ));
                    }

                    // 5xx / other — potentially transient
                    if attempt < MAX_ATTEMPTS {
                        warn!(%serial, %code, attempt, "Transient status error, retrying in {backoff:?}");
                        tokio::time::sleep(backoff).await;
                        backoff *= 2;
                    } else {
                        return Err(format!("HTTP {code} for '{serial}' after {MAX_ATTEMPTS} attempts"));
                    }
                }
                Err(e) => {
                    if attempt < MAX_ATTEMPTS {
                        warn!(%serial, error = %e, attempt, "Network error, retrying in {backoff:?}");
                        tokio::time::sleep(backoff).await;
                        backoff *= 2;
                    } else {
                        return Err(format!("Network error for '{serial}': {e}"));
                    }
                }
            }
        }

        Err(format!("Exhausted {MAX_ATTEMPTS} retries for '{serial}'"))
    }

    // ─── Heartbeat ────────────────────────────────────────────────────────

    /// Send a `POST /providers/{id}/heartbeat` keep-alive.
    ///
    /// Returns `Ok(())` on 2xx.
    /// Returns `Err(ApiError::UnknownProvider)` on 404 (fatal — provider ID unknown).
    /// Retries once after 1 s on transient errors before returning `Err(Transient(...))`.
    pub async fn send_heartbeat(&self, provider_id: &str) -> Result<(), ApiError> {
        let url = format!("{}/providers/{}/heartbeat", self.api_base_url, provider_id);

        for attempt in 1u32..=2 {
            match self.http.post(&url).send().await {
                Ok(resp) => match resp.status().as_u16() {
                    200..=299 => return Ok(()),
                    404 => return Err(ApiError::UnknownProvider),
                    code => {
                        if attempt < 2 {
                            warn!(provider_id, code, "Heartbeat transient error, retrying in 1 s");
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        } else {
                            return Err(ApiError::Transient(format!(
                                "Heartbeat HTTP {code} for provider '{provider_id}'"
                            )));
                        }
                    }
                },
                Err(e) => {
                    if attempt < 2 {
                        warn!(provider_id, error = %e, "Heartbeat network error, retrying in 1 s");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    } else {
                        return Err(ApiError::Transient(format!(
                            "Heartbeat network error for provider '{provider_id}': {e}"
                        )));
                    }
                }
            }
        }

        Err(ApiError::Transient(format!(
            "Heartbeat exhausted retries for provider '{provider_id}'"
        )))
    }

    // ─── SSE connection ───────────────────────────────────────────────────

    /// Open `GET /providers/{id}/connect` and stream parsed events into `tx`.
    ///
    /// Blocks until the server closes the stream or an error occurs.
    ///
    /// # Errors
    /// - [`ApiError::UnknownProvider`] if the server returns 404 — fatal.
    /// - [`ApiError::Transient`] for network failures or unexpected closures — reconnect.
    pub async fn connect_sse(
        &self,
        provider_id: &str,
        tx: mpsc::Sender<ProviderEvent>,
    ) -> Result<(), ApiError> {
        let url = format!("{}/providers/{}/connect", self.api_base_url, provider_id);
        debug!(%url, "Opening SSE connection");

        let response = self
            .sse
            .get(&url)
            .header("Accept", "text/event-stream")
            .header("Cache-Control", "no-cache")
            .send()
            .await
            .map_err(|e| ApiError::Transient(format!("SSE connect failed: {e}")))?;

        match response.status().as_u16() {
            404 => return Err(ApiError::UnknownProvider),
            code if !(200..300).contains(&code) => {
                return Err(ApiError::Transient(format!(
                    "SSE connect returned HTTP {code}"
                )));
            }
            _ => {}
        }

        let mut stream = response.bytes_stream().eventsource();

        while let Some(item) = stream.next().await {
            match item {
                Ok(event) => {
                    // Empty event type / "ping" = server keep-alive; silently skip.
                    if event.event.is_empty() || event.event == "ping" {
                        continue;
                    }

                    debug!(event_type = %event.event, data_len = event.data.len(), "SSE event received");

                    let provider_event = match event.event.as_str() {
                        "provider-config" => {
                            match serde_json::from_str::<Vec<ProviderDeviceConfig>>(&event.data) {
                                Ok(cfg) => ProviderEvent::Config(cfg),
                                Err(e) => {
                                    warn!(error = %e, raw = %event.data, "Failed to parse provider-config");
                                    continue;
                                }
                            }
                        }
                        "device-status" => {
                            match serde_json::from_str::<DeviceEvent>(&event.data) {
                                Ok(dev_event) => ProviderEvent::DeviceStatus(dev_event),
                                Err(e) => {
                                    warn!(error = %e, raw = %event.data, "Failed to parse device-status");
                                    continue;
                                }
                            }
                        }
                        other => {
                            warn!(event_type = other, "Unknown SSE event type, ignoring");
                            continue;
                        }
                    };

                    // If the receiver is gone the provider is shutting down.
                    if tx.send(provider_event).await.is_err() {
                        return Ok(());
                    }
                }
                Err(e) => {
                    return Err(ApiError::Transient(format!("SSE stream error: {e}")));
                }
            }
        }

        Err(ApiError::Transient("SSE stream closed by server".to_string()))
    }
}
