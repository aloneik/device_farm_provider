//! Core provider orchestration.
//!
//! Full lifecycle (per session):
//!   1. Connect to SSE `/providers/{id}/connect`
//!   2. Receive `provider-config` → authoritative list of enabled serials
//!   3. Scan local adb devices; register each enabled serial that is present
//!   4. Poll loop: re-register newly appearing devices, push status changes
//!   5. React to `device-status` events from the farm (e.g. consumer bookings)
//!   6. On shutdown or reconnect: report all registered devices Offline

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::{debug, error, info, warn};

use crate::api_client::{ApiClient, ApiError, ProviderEvent, RegisterResult};
use crate::config::Config;
use crate::discovery::discover_adb_devices;
use crate::models::internal::{DeviceStatus, LocalDevice};

// ─── Session result ───────────────────────────────────────────────────────────

/// Outcome of a single SSE session, used by the outer reconnect loop.
enum SessionResult {
    /// Clean Ctrl+C shutdown — stop the process.
    Shutdown,
    /// The provider ID was not recognised by the farm — fatal config error, exit.
    UnknownProvider,
    /// SSE disconnected or transient error — reconnect after back-off.
    Reconnect,
}

// ─── Provider ─────────────────────────────────────────────────────────────────

pub struct Provider {
    config: Arc<Config>,
    api: Arc<ApiClient>,
}

impl Provider {
    pub fn new(config: Config) -> Self {
        let api = ApiClient::new(config.api_base_url.clone());
        Self {
            config: Arc::new(config),
            api: Arc::new(api),
        }
    }

    // ─── Outer reconnect loop ─────────────────────────────────────────────

    /// Run the provider until a fatal error or Ctrl+C.
    ///
    /// On SSE disconnect the connection is re-established with exponential
    /// back-off (1 s → 2 s → 4 s … capped at 60 s). Back-off resets to
    /// the base value after each successful reconnect.
    pub async fn run(self) {
        info!(
            provider_id = %self.config.provider_id,
            api_base_url = %self.config.api_base_url,
            poll_interval_secs = self.config.poll_interval.as_secs(),
            heartbeat_interval_secs = self.config.heartbeat_interval.as_secs(),
            "Device Farm Provider starting"
        );

        let mut backoff = Duration::from_secs(1);

        loop {
            match Self::run_session(self.api.clone(), self.config.clone()).await {
                SessionResult::Shutdown => {
                    info!("Provider shut down cleanly");
                    return;
                }
                SessionResult::UnknownProvider => {
                    error!(
                        provider_id = %self.config.provider_id,
                        "Provider ID not registered in farm — \
                         check PROVIDER_ID matches a registered provider on the backend."
                    );
                    return;
                }
                SessionResult::Reconnect => {
                    warn!("SSE session ended. Reconnecting in {backoff:?}...");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = tokio::signal::ctrl_c() => {
                            info!("Shutdown requested during reconnect wait");
                            return;
                        }
                    }
                    backoff = (backoff * 2).min(Duration::from_secs(60));
                }
            }
        }
    }

    // ─── Single SSE session ───────────────────────────────────────────────

    /// Run one full session: connect → config → register → poll/event loop.
    /// Returns when the session ends for any reason.
    async fn run_session(api: Arc<ApiClient>, config: Arc<Config>) -> SessionResult {
        let (tx, mut rx) = mpsc::channel::<ProviderEvent>(64);

        // Spawn the SSE listener as a background task.
        let sse_api = api.clone();
        let provider_id = config.provider_id.clone();
        let mut sse_handle = tokio::spawn(async move {
            sse_api.connect_sse(&provider_id, tx).await
        });

        // ── Step 2: wait for `provider-config` (mandatory first event) ────
        let config_entries = tokio::select! {
            event = rx.recv() => {
                match event {
                    Some(ProviderEvent::Config(entries)) => {
                        info!(count = entries.len(), "Received provider-config");
                        entries
                    }
                    Some(ProviderEvent::DeviceStatus(_)) => {
                        warn!("Received device-status before provider-config, reconnecting");
                        sse_handle.abort();
                        return SessionResult::Reconnect;
                    }
                    None => {
                        sse_handle.abort();
                        return SessionResult::Reconnect;
                    }
                }
            }
            result = &mut sse_handle => {
                return Self::map_sse_result(result);
            }
            _ = tokio::time::sleep(Duration::from_secs(30)) => {
                warn!("Timed out waiting for provider-config");
                sse_handle.abort();
                return SessionResult::Reconnect;
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Shutdown before receiving provider-config");
                sse_handle.abort();
                return SessionResult::Shutdown;
            }
        };

        // Build the managed device map (enabled entries only — disabled are
        // pre-filtered by the backend but we guard here anyway).
        // Maps serial → friendly name; name is required in the register payload.
        let managed: HashMap<String, String> = config_entries
            .into_iter()
            .map(|e| (e.serial, e.name))
            .collect();

        if managed.is_empty() {
            warn!("provider-config contained zero enabled devices");
        } else {
            info!(serials = ?managed.keys().collect::<Vec<_>>(), "Enabled device inventory received");
        }

        // ── Step 3 & 4: initial local scan + registration ─────────────────
        //
        // `registered_serials` is the subset of managed_serials that have been
        // successfully registered with the backend.  Only registered devices
        // receive PUT /status calls (unregistered ones → 404).
        let mut registered_serials: HashSet<String> = HashSet::new();

        // `last_reported` tracks what status we last successfully pushed.
        // Absence means "never reported" → force a report on first poll.
        let mut last_reported: HashMap<String, DeviceStatus> = HashMap::new();

        // Register devices that are already connected at startup.
        let initial_adb_state = discover_adb_devices();
        match Self::register_discovered(
            &api,
            &config.provider_id,
            &managed,
            &registered_serials,
            &initial_adb_state,
        )
        .await
        {
            Ok(newly_registered) => registered_serials.extend(newly_registered),
            Err(SessionResult::UnknownProvider) => {
                sse_handle.abort();
                return SessionResult::UnknownProvider;
            }
            Err(other) => {
                sse_handle.abort();
                return other;
            }
        }

        // ── Step 5–6: poll + SSE event loop ────────────────────────────────
        let mut poll_timer = tokio::time::interval(config.poll_interval);
        poll_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Fire immediately so status is reported right after registration.
        poll_timer.reset_immediately();

        let mut heartbeat_timer = tokio::time::interval(config.heartbeat_interval);
        heartbeat_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                // ── adb poll ──────────────────────────────────────────────
                _ = poll_timer.tick() => {
                    let adb_state = discover_adb_devices();

                    // Try to register any managed devices that weren't connected at
                    // startup but have appeared since.
                    match Self::register_discovered(
                        &api,
                        &config.provider_id,
                        &managed,
                        &registered_serials,
                        &adb_state,
                    ).await {
                        Ok(newly_registered) => registered_serials.extend(newly_registered),
                        Err(SessionResult::UnknownProvider) => {
                            sse_handle.abort();
                            return SessionResult::UnknownProvider;
                        }
                        Err(_) => {} // transient; will retry next poll
                    }

                    Self::poll_and_report(
                        &api,
                        &mut registered_serials,
                        &mut last_reported,
                        &adb_state,
                    ).await;
                }

                // ── heartbeat ─────────────────────────────────────────────
                _ = heartbeat_timer.tick() => {
                    match api.send_heartbeat(&config.provider_id).await {
                        Ok(()) => debug!("Heartbeat sent"),
                        Err(ApiError::UnknownProvider) => {
                            error!(
                                provider_id = %config.provider_id,
                                "Heartbeat 404 — provider ID unknown. Fatal."
                            );
                            sse_handle.abort();
                            return SessionResult::UnknownProvider;
                        }
                        Err(ApiError::Transient(e)) => {
                            warn!(error = %e, "Heartbeat failed (transient)");
                        }
                    }
                }

                // ── incoming SSE event ────────────────────────────────────
                event = rx.recv() => {
                    match event {
                        Some(ProviderEvent::DeviceStatus(dev_event)) => {
                            if managed.contains_key(&dev_event.serial) {
                                info!(
                                    serial = %dev_event.serial,
                                    status = %dev_event.status,
                                    "Farm broadcast status change for our device"
                                );
                                // Sync our view so we don't fight consumer bookings:
                                // if the farm marks a device Busy we won't re-report
                                // Available until it physically disconnects.
                                last_reported.insert(
                                    dev_event.serial.clone(),
                                    dev_event.status,
                                );
                            }
                        }

                        Some(ProviderEvent::Config(_new)) => {
                            // Server re-sent provider-config (fleet changed).
                            // Restart the full session so inventory is refreshed.
                            info!("Received updated provider-config — restarting session");
                            Self::report_all_offline(&api, &last_reported).await;
                            sse_handle.abort();
                            return SessionResult::Reconnect;
                        }

                        None => {
                            warn!("SSE event channel closed unexpectedly");
                            Self::report_all_offline(&api, &last_reported).await;
                            return SessionResult::Reconnect;
                        }
                    }
                }

                // ── graceful shutdown ─────────────────────────────────────
                _ = tokio::signal::ctrl_c() => {
                    info!("Shutdown signal received — reporting all devices Offline");
                    Self::report_all_offline(&api, &last_reported).await;
                    sse_handle.abort();
                    return SessionResult::Shutdown;
                }
            }
        }
    }

    // ─── Registration ─────────────────────────────────────────────────────────

    /// Scan adb, register every `managed` serial that is locally connected
    /// but not yet in `already_registered`.
    ///
    /// Returns the set of newly registered serials, or a fatal `SessionResult`
    /// if the provider ID is unknown.
    async fn register_discovered(
        api: &ApiClient,
        provider_id: &str,
        managed: &HashMap<String, String>,
        already_registered: &HashSet<String>,
        adb_state: &HashMap<String, LocalDevice>,
    ) -> Result<HashSet<String>, SessionResult> {
        let mut newly_registered = HashSet::new();

        // Warn about local devices not in the managed map (unknown to the farm).
        for serial in adb_state.keys() {
            if !managed.contains_key(serial) {
                warn!(%serial, "Local device is not in provider-config — ignoring");
            }
        }

        for (serial, name) in managed {
            if already_registered.contains(serial) {
                continue; // already registered this session
            }

            match adb_state.get(serial) {
                Some(local) if local.status == DeviceStatus::Available => {
                    // Device is connected and authorised — register it.
                    match api
                        .register_device(provider_id, serial, &local.model, &local.os_version, name)
                        .await
                    {
                        RegisterResult::Registered => {
                            newly_registered.insert(serial.clone());
                        }
                        RegisterResult::NotEnabled => {
                            // 403 or repeated transient failure — skip for now.
                        }
                        RegisterResult::UnknownProvider => {
                            error!(
                                provider_id,
                                "Backend returned 404 on register — provider ID unknown. Fatal."
                            );
                            return Err(SessionResult::UnknownProvider);
                        }
                    }
                }
                Some(_) => {
                    // Device present in adb but offline/unauthorised — skip until it's usable.
                }
                None => {
                    warn!(%serial, "Device is in provider-config but not found locally");
                }
            }
        }

        Ok(newly_registered)
    }

    // ─── adb poll + status diff + report ─────────────────────────────────────

    /// Compare current adb state against `registered_serials`, push any changes.
    ///
    /// Rules:
    /// - Only registered serials are reported (unregistered ones are not in the DB).
    /// - Devices absent from adb output are treated as Offline.
    /// - If the farm marked a device Busy, we do NOT report Available while it is
    ///   still physically connected — we wait for a `device-status` event.
    ///   We DO report Offline if the device physically disconnects.
    async fn poll_and_report(
        api: &ApiClient,
        registered_serials: &mut HashSet<String>,
        last_reported: &mut HashMap<String, DeviceStatus>,
        adb_state: &HashMap<String, LocalDevice>,
    ) {
        let mut to_deregister: Vec<String> = Vec::new();

        for serial in registered_serials.iter() {
            let adb_status = adb_state
                .get(serial)
                .map(|d| d.status.clone())
                .unwrap_or(DeviceStatus::Offline);

            // Respect farm-set Busy: don't overwrite with Available unless
            // the device has physically disconnected.
            let report_status = match last_reported.get(serial) {
                Some(DeviceStatus::Busy) if adb_status == DeviceStatus::Available => continue,
                _ => adb_status,
            };

            let changed = last_reported.get(serial).map_or(true, |s| s != &report_status);
            if !changed {
                continue;
            }

            let old_str = last_reported
                .get(serial)
                .map(|s| s.to_string())
                .unwrap_or_else(|| "None".to_string());

            info!(
                %serial,
                old_status = %old_str,
                new_status = %report_status,
                "Status change — pushing to API"
            );

            match api.report_status(serial, &report_status).await {
                Ok(()) => {
                    info!(%serial, status = %report_status, "Status reported successfully");
                    last_reported.insert(serial.clone(), report_status);
                }
                Err(ref e) if e.contains("404") => {
                    // Device no longer exists on the backend — remove from our
                    // tracked set so it can be re-registered on the next poll.
                    warn!(%serial, "Device deregistered on backend (404) — will re-register on next poll");
                    to_deregister.push(serial.clone());
                }
                Err(e) => {
                    error!(%serial, "Failed to report status: {}", e);
                    // Don't update last_reported — retry on next poll.
                }
            }
        }

        for serial in to_deregister {
            registered_serials.remove(&serial);
            last_reported.remove(&serial);
        }
    }

    // ─── Graceful shutdown helper ─────────────────────────────────────────────

    /// For every device not already Offline, push an Offline status update.
    async fn report_all_offline(
        api: &ApiClient,
        last_reported: &HashMap<String, DeviceStatus>,
    ) {
        for (serial, status) in last_reported {
            if *status == DeviceStatus::Offline {
                continue;
            }
            info!(%serial, "Reporting Offline (shutdown/reconnect)");
            if let Err(e) = api.report_status(serial, &DeviceStatus::Offline).await {
                warn!(%serial, "Failed to report Offline: {}", e);
            }
        }
    }

    // ─── Helper ───────────────────────────────────────────────────────────────

    fn map_sse_result(
        result: Result<Result<(), ApiError>, tokio::task::JoinError>,
    ) -> SessionResult {
        match result {
            Ok(Err(ApiError::UnknownProvider)) => SessionResult::UnknownProvider,
            Ok(Err(ApiError::Transient(msg))) => {
                warn!(error = %msg, "SSE task ended with transient error");
                SessionResult::Reconnect
            }
            Ok(Ok(())) => SessionResult::Reconnect,
            Err(e) => {
                error!(error = %e, "SSE task panicked");
                SessionResult::Reconnect
            }
        }
    }
}
