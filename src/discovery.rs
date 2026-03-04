//! Local device discovery via `adb devices`.
//!
//! Returns a map of `serial → LocalDevice` that includes the physical model
//! name and OS version retrieved via `adb shell getprop`, required for the
//! device registration step.
//!
//! adb state → farm status mapping
//! ─────────────────────────────────
//!   "device"       → Available   (USB connected and authorised)
//!   "offline"      → Offline
//!   "unauthorized" → Offline     (USB debugging not approved yet)
//!   anything else  → Offline

use std::collections::HashMap;
use std::process::Command;

use tracing::warn;

use crate::models::internal::{DeviceStatus, LocalDevice};

/// Run `adb devices` and return a map of `serial → LocalDevice`.
///
/// For each connected (state == "device") serial, `adb shell getprop` is used
/// to retrieve the model and Android version. Unauthorised / offline entries
/// receive placeholder strings since those properties are inaccessible.
pub fn discover_adb_devices() -> HashMap<String, LocalDevice> {
    let mut devices = HashMap::new();

    match Command::new("adb").arg("devices").output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);

            // First line is always "List of devices attached" — skip it.
            for line in stdout.lines().skip(1) {
                let trimmed = line.trim();

                // Skip blank lines and adb daemon messages (e.g. "* daemon started *")
                if trimmed.is_empty() || trimmed.starts_with('*') {
                    continue;
                }

                // Each device line is "<serial>\t<state>"
                let mut parts = trimmed.splitn(2, '\t');
                let serial = match parts.next() {
                    Some(s) if !s.trim().is_empty() => s.trim().to_string(),
                    _ => continue,
                };
                let state = parts.next().unwrap_or("").trim();

                let status = if state == "device" {
                    DeviceStatus::Available
                } else {
                    DeviceStatus::Offline
                };

                // Only query hardware properties for fully connected devices.
                let (model, os_version) = if status == DeviceStatus::Available {
                    (
                        adb_prop(&serial, "ro.product.model"),
                        adb_prop(&serial, "ro.build.version.release"),
                    )
                } else {
                    ("unknown".to_string(), "unknown".to_string())
                };

                devices.insert(serial, LocalDevice { model, os_version, status });
            }
        }
        Err(e) => {
            warn!(error = %e, "`adb devices` failed — is adb installed and on PATH?");
        }
    }

    devices
}

/// Read a single Android system property from a device via `adb shell getprop`.
/// Returns `"unknown"` if the command fails or the property is empty.
fn adb_prop(serial: &str, prop: &str) -> String {
    Command::new("adb")
        .args(["-s", serial, "shell", "getprop", prop])
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}
