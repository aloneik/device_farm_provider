# Device Farm Provider

A long-lived Rust daemon that discovers locally connected Android/mobile devices
and reports their real-time status to a central **Device Farm API**.

## How it works

```
┌─────────────────────────┐        PUT /devices/{serial}/status
│  Device Farm Provider   │ ──────────────────────────────────▶  Device Farm API
│                         │                                       (http://localhost:3000)
│  • runs `adb devices`   │
│    every POLL_INTERVAL  │
│  • detects state changes│
│  • pushes to API        │
└─────────────────────────┘
```

1. On startup the provider connects to the farm SSE stream, receives its authoritative
   device list, discovers locally connected devices via `adb devices`, and registers each.
2. On every poll cycle it compares the current state against what it last reported.
   Any change is immediately pushed to the API.
3. Network / transient HTTP errors are retried with exponential back-off
   (up to 4 attempts: 500 ms → 1 s → 2 s → 4 s).
4. `404` responses (device not registered in the farm) are logged as warnings and
   do **not** trigger retries.

### Status mapping

| `adb devices` state | Farm status |
|---------------------|-------------|
| `device`            | `Available` |
| `offline`           | `Offline`   |
| `unauthorized`      | `Offline`   |
| Not visible to adb  | `Offline`   |

`Busy` is set by the farm (e.g. when a consumer books a device) and broadcast to the
provider via the SSE stream. The provider respects `Busy` and will not overwrite it
with `Available` until the device physically disconnects from USB.

---

## Prerequisites

| Requirement | Notes |
|-------------|-------|
| Rust ≥ 1.75 | Install via [rustup](https://rustup.rs) |
| `adb` on PATH | Part of Android SDK platform-tools |
| Device Farm API running | Default: `http://localhost:3000` |

---

## Build

```bash
cargo build --release
```

The binary is placed at `target/release/device_farm_provider` (or `.exe` on Windows).

---

## Configuration

Configuration is loaded in this order (highest priority first):
1. Environment variable
2. `provider.toml` in the working directory
3. Hardcoded default

| Variable                    | Default                   | Required | Description                               |
|-----------------------------|---------------------------|----------|-------------------------------------------|
| `PROVIDER_ID`               | —                         | ✅       | Unique provider ID registered in the farm |
| `DEVICE_FARM_URL`           | `http://localhost:3000`   |          | Base URL of the Device Farm API           |
| `POLL_INTERVAL_SECS`        | `5`                       |          | Seconds between `adb devices` polls       |
| `HEARTBEAT_INTERVAL_SECS`   | `30`                      |          | Seconds between heartbeat POSTs           |

### Optional: `provider.toml`

Place a `provider.toml` file in the working directory as an alternative to environment
variables (useful for machines where setting persistent env vars is inconvenient):

```toml
provider_id             = "lab-east"
device_farm_url         = "http://farm.internal:3000"
poll_interval_secs      = 5
heartbeat_interval_secs = 30
```

Environment variables always override values in `provider.toml`.

## Run

### Development

```bash
# Use defaults (API at http://localhost:3000, poll every 5 s)
cargo run

# Custom API URL and poll interval
DEVICE_FARM_URL=http://farm.internal:3000 POLL_INTERVAL_SECS=10 cargo run
```

### Production (release binary)

```bash
DEVICE_FARM_URL=http://farm.internal:3000 \
POLL_INTERVAL_SECS=10 \
./target/release/device_farm_provider
```

### Windows (PowerShell)

```powershell
$env:DEVICE_FARM_URL = "http://farm.internal:3000"
$env:POLL_INTERVAL_SECS = "10"
.\target\release\device_farm_provider.exe
```

---

## Running as a service

### systemd (Linux)

```ini
[Unit]
Description=Device Farm Provider
After=network.target

[Service]
ExecStart=/opt/device_farm_provider/device_farm_provider
Environment=DEVICE_FARM_URL=http://farm.internal:3000
Environment=POLL_INTERVAL_SECS=5
Restart=always
RestartSec=5

[Install]
WantedBy=multi-user.target
```

### Windows Service

Use [NSSM](https://nssm.cc/) or [WinSW](https://github.com/winsw/winsw) to wrap
the binary as a Windows service.

---

## Logging

Structured logs are written to **stdout**:

```
2026-03-04T10:00:00.123Z  INFO Device Farm Provider starting api_base_url=http://localhost:3000 poll_interval_secs=5
2026-03-04T10:00:00.200Z  INFO Status change detected — pushing to API serial=R5CT204WXYZ old_status=None new_status=Available
2026-03-04T10:00:00.210Z  INFO Status reported successfully serial=R5CT204WXYZ status=Available
2026-03-04T10:00:15.300Z  INFO Status change detected — pushing to API serial=R5CT204WXYZ old_status=Available new_status=Busy
2026-03-04T10:00:15.320Z  INFO Status reported successfully serial=R5CT204WXYZ status=Busy
```

Set `RUST_LOG=debug` for verbose output including HTTP request details.

---

## Example flow

```
Provider starts
  → adb discovers: R5CT204WXYZ (device), F2LX9K3MABC (device)
  → PUT /devices/R5CT204WXYZ/status  {"status":"Available"}  ✓ 200
  → PUT /devices/F2LX9K3MABC/status  {"status":"Available"}  ✓ 200

[5 s later — no change, nothing sent]

R5CT204WXYZ starts a test (set status Busy externally via the API or extend provider)
  → PUT /devices/R5CT204WXYZ/status  {"status":"Busy"}        ✓ 200

R5CT204WXYZ test finishes
  → PUT /devices/R5CT204WXYZ/status  {"status":"Available"}   ✓ 200

F2LX9K3MABC cable pulled — disappears from adb devices
  → PUT /devices/F2LX9K3MABC/status  {"status":"Offline"}     ✓ 200
```

---

## Project structure

```
device_farm_provider/
├── Cargo.toml        # Dependencies
├── provider.toml     # Optional local configuration file
├── README.md
└── src/
    ├── api_client.rs # HTTP + SSE client
    ├── config.rs     # Configuration loading (env + provider.toml)
    ├── discovery.rs  # adb device discovery
    ├── models.rs     # Shared data types
    ├── provider.rs   # Core orchestration
    └── main.rs       # Entry point
```
