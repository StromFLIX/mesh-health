# Deploy Mesh Health with Coolify

Deploy **one vault** and **one collector per Linux host**, including the vault host. Enable the frontend in the vault's TOML if you want it. Use a real HTTPS domain that the collectors can reach, preferably over a private network or VPN. The application does not provision DNS, credentials, or app health endpoints for you.

## Single-host install

Use `/compose.coolify.yml` for a Git-based Docker Compose application on the host that runs both roles. The frontend is served by the vault, not a third container.

- In **Persistent Storage**, add two file mounts at `/etc/mesh-health/vault.toml` and `/etc/mesh-health/collector.toml` using the container templates. Set the same collector ID in both files, enable the dashboard on the vault, and use `http://127.0.0.1:18674` for the collector's vault URL and local vault check. Coolify provisions the relative file and disk probe bind paths under the application's storage directory.
- Add installation-specific checks as a file in `/etc/mesh-health/checks.d/` (for example `/etc/mesh-health/checks.d/coolify.toml` in **Persistent Storage**). Each file contains only `[[checks]]` entries. This directory is mounted read-only in the collector, but its individual TOML files can be managed separately from the base config. The collector loads them at startup.
- If the collector TOML is managed as a read-only mount, set `MESH_SUSTAINED_HOST_WARNINGS=true` as a runtime variable to apply the 30-minute, above-90% or above-90°C warning policy to CPU and temperature only. This overrides their warning limits and averaging window without editing the mounted file.
- To group existing checks without changing their schedules, add a TOML file under `/etc/mesh-health/applications.d/` in **Persistent Storage**. Use `[[applications]]` entries with `id`, `name`, and a list of check IDs (see the README). This is a presentation map, not a Coolify API integration.
- The stack publishes the vault on **host loopback only** for the local collector. For browser access, route the `health-vault` service through Coolify's HTTPS proxy on container port 8080. On an existing HTTPS hostname, a path such as `/mesh-health/` works with **Strip Prefix** enabled; use the trailing slash in dashboard links.
- Coolify generates distinct `SERVICE_PASSWORD_64_MESHREADER` and `SERVICE_PASSWORD_64_MESHCOLLECTOR` values. Keep them out of source control and use the reader value, not the collector token, with the vault's `read_user` (default `observer`).
- Verify `/healthz` under the routed path, confirm that the dashboard requires authentication, and check that the collector is reporting. SQLite and history live in the named volume.

For additional hosts, use the separate vault and collector templates below, or add a separate collector app and enroll it in the vault.

### Private runtime health checks

[`runtime-health/adapter.py`](runtime-health/adapter.py) is an optional read-only adapter for services without a suitable HTTP health endpoint. Run it with Python 3.13 and `temporalio==1.20.0` on the worker network, publishing container port `8080` only to a host-loopback port (for example `127.0.0.1:18675`). Do not configure a public route or mount the Docker socket. Set these runtime variables:

| Endpoint | Configuration and signal |
| --- | --- |
| `/temporal` | `TEMPORAL_ADDRESS`: calls the Temporal frontend gRPC health service. |
| `/degiro-daily` | `TEMPORAL_NAMESPACE` and `TEMPORAL_SCHEDULE_ID`: checks Temporal for a successful completion in the last 25 hours. Both scheduled and manually triggered runs of this schedule count; still-running and failed runs do not. This is a rolling window, so a weekday-only schedule can go down over the weekend if there is no recent manual success. |
| `/pullup` | `COOLIFY_URL`, `PULLUP_UUID`, and `COOLIFY_READ_TOKEN`: uses the application status from the Coolify API, not just HTTP success. Create a dedicated token with only the `read` ability and set it as a runtime secret in Coolify. Use HTTPS or the internal `http://coolify:8080` origin. |

Use a normal collector application check per endpoint with a timeout above the adapter's seven-second Temporal deadline, `expected_status = 200`, and `unconfirmed_statuses = [424]`. The adapter returns `424` for unavailable upstream evidence (unconfirmed) and `503` for a failed check (down), including an unreachable Temporal frontend. Replace existing placeholder checks by ID instead of adding duplicate IDs so their dashboard groups and history stay intact.

## 1. Prepare files and credentials for separate applications

1. On the vault host, copy `config/vault.container.toml` to a persistent host path such as `/opt/mesh-health/vault.toml`. Keep the listen address at `0.0.0.0:8080` and the database under `/var/lib/mesh-health`. Enroll each real collector with its ID, name, location if useful, and a distinct `token_env`. Choose a separate `MESH_READ_TOKEN` for the dashboard and read API.
2. On each collector host, copy `config/collector.container.toml` to a persistent path such as `/opt/mesh-health/collector.toml`. Set `id` to the vault entry's ID, set `vault_url` to the vault's public-facing HTTPS origin **without a path or internal port**, and configure actual app health URLs, sampling intervals, and device/sensor paths. The collector file can always use the variable name `MESH_COLLECTOR_TOKEN`; its value is unique to that host and matches the corresponding variable on the vault.
3. Generate different long random values for each secret (for example with `openssl rand -hex 32`); configure the values as **runtime-only** Coolify Environment Variables. Don't commit them or pass them as Docker build arguments. For additional vault collectors, add corresponding environment mappings to the vault Compose file, e.g. `MESH_EDGE_TOKEN: ${MESH_EDGE_TOKEN:?}`, without secret values, or supply the matching variables from an existing secure runtime env file. Adjust or remove the example `MESH_COLLECTOR_TOKEN` mapping if not used by the vault.
4. Make the config files readable by container UID 10001. Keep secrets out of URLs and supply app token variables as runtime entries if used. On each host, create a dedicated probe directory **on the disk/filesystem you want to measure**, e.g. `/var/lib/mesh-health/probe`, and make it traversable by UID 10001. To measure a different mounted disk, set `MESH_COLLECTOR_DISK_PATH` to a directory on that filesystem. Never bind the entire host root for this.

## 2. Deploy the vault once

- Create a Git-based **Docker Compose** Application on the selected vault server. Set base directory `/` and Compose location `/compose.vault.yml`. Use the normal (not raw) deployment mode so Coolify generates the reverse-proxy routing.
- Set `MESH_VAULT_CONFIG` to the absolute TOML path on that host. Set the read token and enrolled collector token variables. Verify the bind mount points to an existing file and the named storage volume remains attached across redeploys.
- Assign the HTTPS dashboard/ingest domain to the `health-vault` service, targeting port `8080`. In Coolify versions using a domain suffix for the internal port, enter a domain of the form `https://status.example.com:8080`; clients use `https://status.example.com` on HTTPS port 443.
- Deploy. Check the container health and `https://<vault-domain>/healthz`. With the dashboard enabled, open the domain as the configured read user. Servers should be listed as waiting until their collectors report.

## 3. Deploy a collector on every server

- Create a Git-based Docker Compose Application on each selected server. Use base directory `/` and Compose location `/compose.collector.yml`. Do not assign a domain, expose a port, or connect to a predefined bridge network; the collector uses Linux `network_mode: host` so it can probe host-loopback services. If your Coolify version injects a bridge network anyway, choose the **Raw** Compose deployment mode for the collector to use the checked-in definition unchanged.
- Set `MESH_COLLECTOR_CONFIG` to the absolute host TOML path, `MESH_COLLECTOR_DISK_PATH` if different from the default directory, and the host's unique `MESH_COLLECTOR_TOKEN`. Verify that the device and metrics paths exist on that host. Add runtime variables for any application endpoint tokens.
- Deploy and inspect the collector logs, then check the server's card in the vault dashboard. A running collector container alone does not prove delivery; the vault should show the server reporting and its checks updating.
- For apps reachable on the host, use actual health URLs such as `http://127.0.0.1:8000/healthz`. A container accessible only by Compose service name on another bridge is not reachable via that name in host mode. Use a verified host-reachable health route (prefer loopback/private exposure), or adapt that host's collector networking to the existing bridge. Don't publish private services just to monitor them.

The collector process runs without extra capabilities and reads only the configured host filesystem view plus read-only Linux counters and sysfs. Use Linux on the physical host (64-bit OS for Raspberry Pi recommended); Docker Desktop or a VM only exposes its Linux kernel/view. Don’t expose the Docker socket to collectors.

## 4. Verify and maintain

- Confirm **each** enrolled server has fresh CPU and app readings. On an intentionally failing test endpoint, check that an application issue appears, clears when the endpoint recovers, and differs from a threshold or collector reporting issue.
- Keep the vault on one instance and its SQLite volume on local persistent storage. Use a SQLite-aware backup (e.g. the SQLite online backup command) or stop the vault and back up its data volume consistently; do not copy only the live database file out from under WAL writes.
- Changes to TOML or secrets require restarting the relevant apps. The vault admin surface is intentionally config-only. Health never depends on the dashboard being enabled.

### Local Compose check

For local Docker on Linux only, set distinct `MESH_READ_TOKEN` and `MESH_COLLECTOR_TOKEN` values in your shell. Create the probe directory or point `MESH_COLLECTOR_DISK_PATH` at a suitable existing directory, then run:

```sh
docker compose -f compose.vault.yml -f compose.local.yml up -d --build
docker compose -f compose.collector.yml up -d --build
```

The override binds the vault on host loopback, so the example collector can report to it. Do **not** use that override for Coolify; the vault's Coolify proxy handles ingress.
