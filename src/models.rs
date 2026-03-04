//! Shared data models for the Device Farm Provider.
//!
//! Split into three concerns:
//!   - [`internal`]  — types used only within provider logic (not serialized)
//!   - [`inbound`]   — types deserialized from server responses / SSE events
//!   - [`outbound`]  — types serialized into HTTP request bodies
//!
//! Top-level re-exports allow the rest of the codebase to use flat paths
//! (e.g. `crate::models::DeviceStatus`) while sub-module paths make the
//! intent explicit where it matters (e.g. `crate::models::outbound::RegisterPayload`).

// ─── Internal ─────────────────────────────────────────────────────────────────

/// Types used purely within the provider process — never sent to or received
/// from the API directly.
pub mod internal {
    use serde::{Deserialize, Serialize};

    /// The three lifecycle states a device can be in.
    ///
    /// This is the canonical definition; inbound and outbound types reference
    /// it via `super::internal::DeviceStatus`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub enum DeviceStatus {
        Available,
        Busy,
        Offline,
    }

    impl std::fmt::Display for DeviceStatus {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                DeviceStatus::Available => write!(f, "Available"),
                DeviceStatus::Busy => write!(f, "Busy"),
                DeviceStatus::Offline => write!(f, "Offline"),
            }
        }
    }

    /// Everything the provider knows about a locally connected device,
    /// as discovered via `adb devices` + `adb shell getprop`.
    ///
    /// This type never leaves the process — it is only used to build
    /// outbound registration payloads and drive the status diff logic.
    #[derive(Debug, Clone)]
    pub struct LocalDevice {
        pub model: String,
        pub os_version: String,
        pub status: DeviceStatus,
    }
}

// ─── Inbound ──────────────────────────────────────────────────────────────────

/// Types deserialized from server responses and SSE event payloads.
pub mod inbound {
    use serde::Deserialize;

    use super::internal::DeviceStatus;

    /// One entry in the `provider-config` SSE event.
    /// Describes a device the farm expects this provider to manage.
    #[derive(Debug, Clone, Deserialize)]
    pub struct ProviderDeviceConfig {
        pub serial: String,
        /// Human-readable label assigned to the device in the farm UI.
        pub name: String,
    }

    /// Full device object returned by the register and status endpoints.
    #[allow(dead_code)]
    #[derive(Debug, Clone, Deserialize)]
    pub struct Device {
        pub serial: String,
        pub name: String,
        pub model: String,
        pub os_version: String,
        pub status: DeviceStatus,
        pub provider_id: String,
    }

    /// Payload broadcast on the SSE `device-status` event when any device
    /// in the farm changes status.
    #[allow(dead_code)]
    #[derive(Debug, Clone, Deserialize)]
    pub struct DeviceEvent {
        pub serial: String,
        pub model: String,
        pub status: DeviceStatus,
    }
}

// ─── Outbound ─────────────────────────────────────────────────────────────────

/// Types serialized into HTTP request bodies sent to the API.
pub mod outbound {
    use serde::Serialize;

    use super::internal::DeviceStatus;

    /// Request body for `POST /providers/{provider_id}/devices/{serial}/register`.
    #[derive(Debug, Serialize)]
    pub struct RegisterPayload {
        /// Human-readable label from the farm's provider-config.
        pub name: String,
        pub model: String,
        pub os_version: String,
    }

    /// Request body for `PUT /devices/{serial}/status`.
    #[derive(Debug, Serialize)]
    pub struct StatusPayload {
        pub status: DeviceStatus,
    }
}

// ─── Flat re-exports ──────────────────────────────────────────────────────────

#[allow(unused_imports)]
pub use internal::{DeviceStatus, LocalDevice};
#[allow(unused_imports)]
pub use inbound::{Device, DeviceEvent, ProviderDeviceConfig};
#[allow(unused_imports)]
pub use outbound::{RegisterPayload, StatusPayload};
