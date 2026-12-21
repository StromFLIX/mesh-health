# Mesh Health

A read-only status page for a small Linux fleet. Despite the name, Mesh Health is a **star**: one collector per server, one central vault, and an optional dashboard served by that vault. Collectors don't talk to one another, and the browser never talks to collectors or monitored applications.

```text
server A · health-collector ──┐
server B · health-collector ──┼── HTTPS → health-vault → SQLite
server C · health-collector ──┘                      └→ optional dashboard
```

| Component | What it does |
| --- | --- |
| `health-collector` | Samples Linux metrics, measures DNS and internet throughput, and calls configured HTTP health endpoints. Sends heartbeats and observations to the vault. No listening port. |
| `health-vault` | Authenticates collectors, stores samples and history, and computes which checks are operational, degraded, down, or unconfirmed. |
| `health-vault-frontend` | Shows the fleet verdict and current issues above compact server sections, with a status history strip for every app. No settings, admin UI, or separate web process. |

## Run locally

Linux, Rust 1.91.1+, and a C toolchain for bundled SQLite. From the repository root:

```sh
cargo build --locked --workspace
export MESH_READ_TOKEN="$(openssl rand -hex 32)"
export MESH_COLLECTOR_TOKEN="$(openssl rand -hex 32)"
./target/debug/health-vault config/vault.toml &
vault_pid=$!
./target/debug/health-collector config/collector.toml &
collector_pid=$!
```

Open [http://127.0.0.1:8080](http://127.0.0.1:8080) as `observer` with the local value of `MESH_READ_TOKEN`. The example collector checks CPU, memory, disk usage, and the vault's own `/healthz` endpoint. CPU needs two readings before it shows a value. Stop both processes with `kill "$collector_pid" "$vault_pid"`.

For **static dashboard previews** that need no server or credentials, run `python3 scripts/preview.py previews` and open either generated HTML file. These are labeled samples, not readings from your fleet.

## Configuration

The vault and each collector load a TOML file at startup. Restart the relevant process after editing it. Secret values live in environment variables, not in the files.

- **Vault:** [config/vault.toml](config/vault.toml) has the read username, secret name, listen address, SQLite location, retention (default 7 days), dashboard enable/refresh settings, and the enrolled server list. Give each collector a unique ID, unique secret, display name, and heartbeat expiry. Choose an expiry comfortably longer than the collector's report interval plus network timeout.
- **Collector:** [config/collector.toml](config/collector.toml) has a vault origin, a matching collector ID and secret, a report interval, and one `[[checks]]` entry per metric or app. Each check has its own `every_seconds` interval, optional `stale_after_seconds`, and optional `limits`. Network probes also accept `timeout_seconds`; `initial_delay_seconds` can stagger checks at startup. A slow probe does not block another probe or the heartbeat. An optional second command-line argument loads `[[checks]]` from one TOML file or the regular `.toml` files in a directory.
- **Limits:** Crossing `warn_above` or `warn_below` produces a degradation. Comparisons are strict. Older `critical_above` and `critical_below` values still load as threshold checks and also produce a degradation, not a failed probe. Missing sensors, expired readings, and silent collectors are **unconfirmed**, never green.
- **CPU and temperature averaging:** Set `average_over_seconds = 1800` on a CPU or temperature check to test the trailing 30-minute, time-weighted average rather than the latest reading. The examples warn above 90% CPU or 90°C. The dashboard shows a partial average as soon as a reading is available. The average does not contribute to alerts until a complete window is available after startup, a failed read, or a gap longer than two sampling intervals. The window must cover at least two sample intervals and at most one hour. Omit the setting for instantaneous threshold evaluation.
- **App checks:** an HTTP GET measures time to response headers. Expect any 2xx (default) or configure an exact 2xx with `expected_status`. A route-only check can explicitly expect a 401 authentication challenge without credentials; this verifies the gate, not the app behind it. A latency breach marks the app degraded. An unexpected HTTP status, connection failure, or timeout marks it down unless an explicit status override applies. Use `degraded_statuses` to mark specific responses as degraded even if they'd otherwise be accepted, or `unconfirmed_statuses` to map selected 4xx/5xx responses to unconfirmed instead of degraded. Redirects are not followed, and response bodies are not interpreted. For a protected health endpoint, use `bearer_token_env`. If an app has no accessible probe, `source = { kind = "unconfigured_application", reason = "…" }` lists it as unconfirmed instead of guessing its health.
- **Dashboard:** set `dashboard_enabled = false` for API-only operation, or set `dashboard_refresh_seconds` to change polling. Set `dashboard_history_window` on the vault to a whole number of hours, days, or weeks, from `1h` to `52w` (default `"24h"`; examples: `"7d"`, `"30d"`, `"52w"`). There is no window picker or configuration UI.

[config/optional-checks.toml](config/optional-checks.toml) covers checks that need hardware or endpoints specific to a host:

| Check | Measurement |
| --- | --- |
| CPU and memory | Top-level Linux CPU busy time from `/proc/stat`, and memory used relative to `MemAvailable`. |
| Temperature and fan | Read Linux thermal/hwmon sensors (°C and RPM); by default use the highest temperature and lowest fan RPM found. Pin a specific sensor if needed. A NAS or Pi without a readable sensor should omit that check. |
| Disk space and I/O | Filesystem occupancy at a configured mounted path, and percentage of time a named block device is busy. These are separate checks. |
| DNS | A fresh IPv4 DNS query using system DNS servers or an explicit `resolver` address and port. Optionally require a specific answer with `expected_ipv4`. Local hosts-file answers and in-process caching are bypassed. |
| Download and upload | Actual timed bytes in Mbps to a configured HTTP(S) endpoint. Choose an off-site endpoint you control or have permission to use, a download that can serve the configured byte count, and an upload endpoint that consumes the whole POST before acknowledging. This measures your path to that endpoint, not a standardized ISP speed test. Keep these probes infrequent. |

The collector buffers up to 1,024 pending samples in RAM. It retries reports in batches of up to 96 queued observations, with a current snapshot on every report; the vault deduplicates history. Older queued samples can be dropped during long outages or if check rates outpace reports; the queue is lost on collector restart. Once stored, history survives vault restarts. There is no alert delivery or HA vault in this draft.

### Application groups

Give related application checks a shared, stable ID in the collector configuration:

```toml
[[applications]]
id = "example"
name = "Example"
checks = [{ id = "example-api", label = "API" }, "example-web"]
```

Members reference existing check IDs. The optional `label` changes only the name shown for that check. A group is local to one collector and can include any application checks, regardless of where they run. Checks not assigned to a group are shown individually. The group shows the worst current state among its members. Healthy groups collapse to a single row by default; groups with degraded, down, or unconfirmed checks open automatically. Select the group row to show or hide individual checks, each with its own latency, history, and issue link. Changing group membership does not reset history.

Put `[[applications]]` in the base collector TOML, or load group definitions from a file or directory passed as the third configuration path, after the additional-checks path. Restart the collector to apply changes.

### App history

Each bar shows the **worst recorded app status** in a time interval. Green is up, yellow is degraded, red is down, and gray means no confirmed reading. Existing samples recorded as degraded remain degraded; the vault cannot retrospectively distinguish warnings from failures that were recorded under that one state. A green interval is not a guarantee of continuous availability between checks. Hover, tap, or focus a strip and use the arrow keys for its time and result. The current app status is separate: a recovered app can be up now and still show a red bar from earlier.

**Past incidents** appears below Current issues. It shows the latest two recovered check incidents by default, with up to 20 available on expansion. The lookback is seven days or the raw sample retention period, whichever is shorter. Consecutive problem readings are grouped. If the same check fails again within five minutes of a recovery, it stays in the same incident. Overlapping incidents for server metrics on the same host, or checks in the same application group on that host, are bundled together and list the affected checks. The entry shows its worst recorded state, first detection, final recovery (both in UTC), and the number of occurrences if it recurred. Missing or unconfirmed readings don’t count as recovery. Bundling only affects history, not current check status. This history is derived from readings for currently configured checks, not a record of every outage.

The overview shows up to three QR links to affected apps or servers. With no current issue, it links to recent incident targets, or to the server or fleet overview when there are none. Scanning opens the same dashboard at the relevant check, app group, or server; normal dashboard authentication still applies. The codes are generated locally in the browser with the bundled MIT-licensed `qrcode-generator` (2.0.4).

The vault keeps bounded summaries separately from raw samples. For example, the 24-hour window shows half-hour bars and the 52-week window shows weekly bars. Intervals are time-aligned; the first and last can overlap a window boundary. Increasing the window does not require raising raw `retention_days`. On upgrade, the vault seeds summaries from retained raw samples for apps in the last known inventory. Time before available records remains gray.

### Vault HTTP endpoints

| Endpoint | Authentication |
| --- | --- |
| `GET /healthz` | None; readiness of the vault and its storage, no fleet data. |
| `GET /` | HTTP Basic, if the dashboard is enabled. |
| `GET /api/v1/status` | HTTP Basic; current servers, checks, issues, and summarized app history. |
| `GET /api/v1/history/{collector}/{check}?limit=120` | HTTP Basic; recent stored samples, newest first, up to 1,000. |
| `GET /api/v1/incidents` | HTTP Basic; up to 20 recovered incidents, newest recovery first, from the last seven days of retained check samples. |
| `POST /api/v1/collectors/{collector}/report` | Bearer secret unique to the enrolled collector. |

The status API includes shared `app_history` metadata (window label, first aligned bucket timestamp, duration in milliseconds per bucket, and bucket count). Grouped checks include an `application` object with the stable `id` and display `name`. Each application check has a `history` string with one character per bucket, oldest first: `o` up, `w` degraded, `x` down, `?` unconfirmed, and `.` no samples.

Use HTTPS outside local development. Read and write credentials are separate. Keep fleet data on a private network or VPN if possible.

## Coolify

Use [compose.coolify.yml](compose.coolify.yml) for a combined vault and collector on one host, or [compose.vault.yml](compose.vault.yml) once and [compose.collector.yml](compose.collector.yml) on **each** Linux server, including the vault host. The vault is the only service that needs a domain, and the dashboard runs inside the same container if enabled. See [the deployment guide](deploy/coolify.md) for volumes, host paths, secrets, and verification.

## Verify

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build --locked --workspace
python3 scripts/smoke_test.py target/debug
```

The smoke test starts temporary local processes and probes; it exercises all source types, authentication, warning and recovery, stale status, headless operation, and SQLite history after a vault restart. [DESIGN.md](DESIGN.md) records the dashboard design based on [Impeccable's Operate guidance](https://impeccable.style/designing).
