#!/usr/bin/env python3
"""Run the collector, vault and a controlled local HTTP endpoint end to end (Linux)."""
import argparse
import base64
import json
import os
import secrets
import socket
import subprocess
import tempfile
import threading
import time
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

TRANSFER_SIZE = 32 * 1024


class Probes(BaseHTTPRequestHandler):
    status = 200
    counts = {"app": 0, "download": 0, "upload": 0}
    lock = threading.Lock()

    def do_GET(self):
        if self.path == "/health":
            with self.lock:
                self.counts["app"] += 1
                status = self.status
            self.send_response(status)
            self.send_header("Content-Length", "0")
            self.end_headers()
        elif self.path == "/protected":
            assert not self.headers.get("Authorization")
            self.send_response(401)
            self.send_header("WWW-Authenticate", 'Basic realm="Test"')
            self.send_header("Content-Length", "0")
            self.end_headers()
        elif self.path == "/download":
            if self.headers.get("Range") != f"bytes=0-{TRANSFER_SIZE - 1}":
                self.send_error(400)
                return
            with self.lock:
                self.counts["download"] += 1
            self.send_response(206)
            self.send_header("Content-Range", f"bytes 0-{TRANSFER_SIZE - 1}/{TRANSFER_SIZE}")
            self.send_header("Content-Length", str(TRANSFER_SIZE))
            self.end_headers()
            self.wfile.write(b"x" * TRANSFER_SIZE)
        else:
            self.send_error(404)

    def do_POST(self):
        if self.path != "/upload" or int(self.headers.get("Content-Length", 0)) != TRANSFER_SIZE:
            self.send_error(400)
            return
        if len(self.rfile.read(TRANSFER_SIZE)) != TRANSFER_SIZE:
            self.send_error(400)
            return
        with self.lock:
            self.counts["upload"] += 1
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_args):
        pass


@contextmanager
def process(executable, config, env, log_path, *extra_configs):
    args = [executable, config, *extra_configs]
    with log_path.open("wb") as log:
        child = subprocess.Popen(args, env=env, stdout=log, stderr=subprocess.STDOUT)
        try:
            yield child
        except BaseException:
            if child.poll() is not None:
                print(f"{executable.name} exited {child.returncode}; log: {log_path.read_text(errors='replace')}")
            raise
        finally:
            child.terminate()
            try:
                child.wait(4)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(4)


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request(origin, route, credential=None, data=None):
    headers = {"Authorization": credential} if credential else {}
    if data is not None:
        headers["Content-Type"] = "application/json"
    try:
        with urlopen(Request(origin + route, headers=headers, data=data), timeout=2) as response:
            return response.status, response.headers, response.read()
    except HTTPError as error:
        with error:
            return error.code, error.headers, error.read()


def wait_for(description, condition, seconds=12):
    deadline = time.monotonic() + seconds
    while True:
        try:
            result = condition()
            if result:
                return result
        except (URLError, ConnectionError):
            pass
        if time.monotonic() >= deadline:
            raise AssertionError(f"timed out waiting for {description}")
        time.sleep(0.12)


def fixture(root, vault_port, probe_port):
    procfs = root / "proc"
    procfs.mkdir()
    for name in ("stat", "meminfo"):
        (procfs / name).symlink_to(f"/proc/{name}")
    (procfs / "diskstats").write_text("259 0 testdisk 1 2 3 4 5 6 7 8 9 42 12\n")
    thermal = root / "sys/class/thermal/thermal_zone0/temp"
    thermal.parent.mkdir(parents=True)
    thermal.write_text("61000\n")
    fan = root / "sys/class/hwmon/hwmon0/fan1_input"
    fan.parent.mkdir(parents=True)
    fan.write_text("1920\n")
    vault_cfg = root / "vault.toml"
    vault_cfg.write_text(f'''
listen = "127.0.0.1:{vault_port}"
database = {json.dumps(str(root / "vault.sqlite3"))}
dashboard_enabled = true
dashboard_refresh_seconds = 2
retention_days = 2
read_user = "observer"
read_token_env = "MESH_TEST_READER"
[[collectors]]
id = "test-node"
name = "Test node"
token_env = "MESH_TEST_COLLECTOR"
stale_after_seconds = 4
''')
    collector_cfg = root / "collector.toml"
    collector_cfg.write_text(f'''
id = "test-node"
vault_url = "http://127.0.0.1:{vault_port}"
token_env = "MESH_TEST_COLLECTOR"
report_every_seconds = 1
report_timeout_seconds = 2
procfs = {json.dumps(str(procfs))}
sysfs = {json.dumps(str(root / "sys"))}

[[checks]]
id = "cpu"
label = "CPU"
every_seconds = 1
source = {{ kind = "cpu" }}

[[checks]]
id = "memory"
label = "Memory"
every_seconds = 2
source = {{ kind = "memory" }}

[[checks]]
id = "temperature"
label = "Temperature"
every_seconds = 1
average_over_seconds = 3
source = {{ kind = "temperature" }}
limits = {{ warn_above = 90, critical_above = 97 }}

[[checks]]
id = "fan"
label = "Fan"
every_seconds = 2
source = {{ kind = "fan" }}

[[checks]]
id = "disk"
label = "Disk used"
every_seconds = 2
source = {{ kind = "disk_space", path = {json.dumps(str(root))} }}

[[checks]]
id = "disk-io"
label = "Disk busy"
every_seconds = 1
source = {{ kind = "disk_io", device = "testdisk" }}

[[checks]]
id = "download"
label = "Download"
every_seconds = 3
source = {{ kind = "download", url = "http://127.0.0.1:{probe_port}/download", bytes = {TRANSFER_SIZE} }}

[[checks]]
id = "upload"
label = "Upload"
every_seconds = 3
source = {{ kind = "upload", url = "http://127.0.0.1:{probe_port}/upload", bytes = {TRANSFER_SIZE} }}

[[checks]]
id = "test-app"
label = "Test app"
every_seconds = 1
timeout_seconds = 2
source = {{ kind = "application", url = "http://127.0.0.1:{probe_port}/health", expected_status = 200, degraded_statuses = [429], unconfirmed_statuses = [424] }}
''')
    checks_dir = root / "checks.d"
    checks_dir.mkdir()
    (checks_dir / "route.toml").write_text(f'''
[[checks]]
id = "protected-route"
label = "Protected route"
every_seconds = 2
initial_delay_seconds = 1
timeout_seconds = 2
source = {{ kind = "application", url = "http://127.0.0.1:{probe_port}/protected", expected_status = 401 }}
''')
    (checks_dir / "notes.txt").write_text("Only TOML files should be loaded.\n")
    applications = root / "applications.toml"
    applications.write_text('''
[[applications]]
id = "test-service"
name = "Test service"
checks = [{ id = "test-app", label = "API" }, "protected-route"]
''')
    return vault_cfg, collector_cfg, checks_dir, applications, thermal


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary_dir", type=Path, help="A Cargo build directory, such as target/debug")
    binaries = parser.parse_args().binary_dir.resolve()
    vault_path = binaries / "health-vault"
    collector_path = binaries / "health-collector"
    env = {**os.environ, "MESH_TEST_READER": secrets.token_hex(32), "MESH_TEST_COLLECTOR": secrets.token_hex(32)}
    credential = "Basic " + base64.b64encode(f"observer:{env['MESH_TEST_READER']}".encode()).decode()
    writer = f"Bearer {env['MESH_TEST_COLLECTOR']}"
    port = free_port()
    origin = f"http://127.0.0.1:{port}"
    with tempfile.TemporaryDirectory(prefix="mesh-health-smoke-") as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Probes) as server, ExitStack() as stack:
        root = Path(tmp)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        stack.callback(server.shutdown)
        vault_cfg, collector_cfg, checks_dir, applications, temp = fixture(root, port, server.server_port)

        def snapshot():
            status, _, body = request(origin, "/api/v1/status", credential)
            assert status == 200, f"status endpoint returned HTTP {status}"
            return json.loads(body)

        def app_history(record):
            series = next(check["history"] for check in record["servers"][0]["checks"] if check["id"] == "test-app")
            assert len(series) == record["app_history"]["bucket_count"]
            return series

        def history(check):
            status, _, body = request(origin, f"/api/v1/history/test-node/{check}?limit=100", credential)
            assert status == 200, f"history endpoint returned HTTP {status}"
            return json.loads(body)

        def incidents():
            status, _, body = request(origin, "/api/v1/incidents", credential)
            assert status == 200
            return json.loads(body)

        def state(expected):
            record = snapshot()
            return record if record["health"] == expected else None

        with process(vault_path, vault_cfg, env, root / "vault.log"):
            wait_for("vault readiness", lambda: request(origin, "/healthz")[0] == 200)
            assert request(origin, "/")[0] == 401
            assert request(origin, "/api/v1/status", writer)[0] == 401
            assert request(origin, "/api/v1/incidents")[0] == 401
            assert request(origin, "/api/v1/incidents", writer)[0] == 401
            assert incidents() == {"window_days": 2, "incidents": []}
            assert request(origin, "/api/v1/collectors/test-node/report", credential, b"{}")[0] == 401
            assert request(origin, "/api/v1/collectors/not-enrolled/report", writer, b"{}")[0] == 401
            assert request(origin, "/api/v1/collectors/test-node/report", writer, b'{"checks":[]}')[0] == 422
            status, headers, html = request(origin, "/", credential)
            assert status == 200 and b"Fleet status" in html
            assert "default-src 'none'" in headers["Content-Security-Policy"]
            assert request(origin, "/assets/dashboard.js", credential)[0] == 200
            assert request(origin, "/assets/qrcode.js", credential)[0] == 200
            assert request(origin, "/assets/qrcode.js")[0] == 401
            waiting = snapshot()
            assert waiting["health"] == "unknown" and waiting["servers"][0]["reporting"] == "waiting"
            assert waiting["refresh_every_seconds"] == 2
            assert waiting["app_history"]["window"] == "24h"
            print("vault readiness, private dashboard/API, scoped ingest, and waiting state: OK", flush=True)

            collector = ExitStack()
            stack.callback(collector.close)
            collector.enter_context(process(
                collector_path, collector_cfg, env, root / "collector.log", checks_dir, applications
            ))
            def temperature_sample(warming_up):
                record = snapshot()
                reading = next((c for c in record["servers"][0]["checks"] if c["id"] == "temperature"), None)
                return record if reading and reading["warming_up"] == warming_up and reading["value"] == 61 else None

            warming = wait_for("partial temperature average", lambda: temperature_sample(True))
            assert not any(i.get("check_id") == "temperature" for i in warming["issues"])
            wait_for("complete temperature average", lambda: temperature_sample(False))
            clear = wait_for("all configured probes to report", lambda: state("ok"))
            checks = {check["id"]: check for check in clear["servers"][0]["checks"]}
            assert len(checks) == 10 and clear["issues"] == []
            assert checks["protected-route"]["http_status"] == 401 and checks["protected-route"]["health"] == "ok"
            assert 0 <= checks["cpu"]["value"] <= 100
            assert 0 <= checks["memory"]["value"] <= 100
            assert checks["temperature"]["value"] == 61
            assert checks["fan"]["value"] == 1920
            assert 0 <= checks["disk"]["value"] <= 100 and checks["disk-io"]["value"] == 0
            assert checks["download"]["value"] > 0 and checks["upload"]["value"] > 0
            assert checks["test-app"]["http_status"] == 200
            assert app_history(clear).endswith("o") and "." in app_history(clear)
            assert "history" not in checks["cpu"] and "application" not in checks["cpu"]
            group = {"id": "test-service", "name": "Test service"}
            assert checks["test-app"]["application"] == checks["protected-route"]["application"] == group
            assert checks["test-app"]["label"] == "API" and checks["protected-route"]["label"] == "Protected route"
            before_restart = history("test-app")[0]["sampled_at_ms"]
            print("CPU, memory, temperature, fan, space, disk I/O, download, upload, app endpoint: OK", flush=True)

            temp.write_text("92000\n")
            with Probes.lock:
                Probes.status = 429

            def two_issues():
                current = state("degraded")
                return current if current and len(current["issues"]) == 2 else None

            degraded = wait_for("temperature and application warnings", two_issues)
            assert {issue["scope"] for issue in degraded["issues"]} == {"server", "application"}
            assert any(
                "Rolling average" in issue["detail"] and "90°C" in issue["detail"]
                for issue in degraded["issues"]
            )
            assert any(
                "429" in issue["detail"] and issue["check_id"] == "test-app"
                and issue["title"] == "Test node · Test service · API" for issue in degraded["issues"]
            )
            assert "w" in app_history(degraded)
            assert not incidents()["incidents"], "open incidents must not be shown as recovered"
            with Probes.lock:
                Probes.status = 503
            def failed_app():
                current = snapshot()
                if any(issue["scope"] == "application" and "503" in issue["detail"] for issue in current["issues"]):
                    return current

            stopped = wait_for("application HTTP 503 to report as down", failed_app)
            assert stopped["health"] == "down"
            assert [issue["health"] for issue in stopped["issues"]] == ["down", "degraded"]
            assert "x" in app_history(stopped)
            with Probes.lock:
                Probes.status = 424
            temp.write_text("61000\n")

            def unconfirmed_app():
                current = snapshot()
                app = next(c for c in current["servers"][0]["checks"] if c["id"] == "test-app")
                return current if app["health"] == "unknown" and app.get("http_status") == 424 else None

            wait_for("application HTTP 424 to report as unconfirmed", unconfirmed_app)
            assert not any(i["check_id"] == "test-app" for i in incidents()["incidents"])
            with Probes.lock:
                Probes.status = 200
            recovered = wait_for("recovery to All good", lambda: state("ok"))
            assert "x" in app_history(recovered)
            first_recovery = next(i for i in incidents()["incidents"] if i["check_id"] == "test-app")
            assert first_recovery["occurrences"] == 1
            with Probes.lock:
                Probes.status = 429
            wait_for("repeat degradation", lambda: state("degraded"))
            assert not any(i["check_id"] == "test-app" for i in incidents()["incidents"])
            with Probes.lock:
                Probes.status = 200
            wait_for("recovery from repeat degradation", lambda: state("ok"))
            saved_incidents = incidents()["incidents"]
            assert len(saved_incidents) == 2
            past = next(i for i in saved_incidents if i["check_id"] == "test-app")
            assert past["title"] == "Test node · Test service · API" and "503" in past["detail"]
            assert past["health"] == "down" and past["occurrences"] == 2
            assert past["target_id"] == "application-test-node:test-service"
            assert past["affected_checks"] == ["API"]
            assert past["first_seen_at_ms"] == first_recovery["first_seen_at_ms"]
            assert past["recovered_at_ms"] > first_recovery["recovered_at_ms"]
            temp_incident = next(i for i in saved_incidents if i["check_id"] == "temperature")
            assert temp_incident["health"] == "degraded" and temp_incident["occurrences"] == 1
            observed = {row["sampled_at_ms"]: row["sample"]["health"] for row in history("test-app")}
            assert observed[past["first_seen_at_ms"]] == "degraded"
            assert observed[past["recovered_at_ms"]] == "ok"
            assert past["first_seen_at_ms"] < past["recovered_at_ms"]
            print("server warning, app degradation, recovery, and recorded incident history: OK", flush=True)

        # The collector stays running through the vault outage. Read samples taken in that gap after restart.
        offline_since = time.time_ns() // 1_000_000
        time.sleep(3.5)
        back_at = time.time_ns() // 1_000_000
        vault_cfg.write_text(
            vault_cfg.read_text().replace("dashboard_enabled = true", "dashboard_enabled = false")
            .replace("dashboard_refresh_seconds = 2", 'dashboard_refresh_seconds = 2\ndashboard_history_window = "52w"')
        )
        with process(vault_path, vault_cfg, env, root / "vault-headless.log"):
            wait_for("headless vault readiness", lambda: request(origin, "/healthz")[0] == 200)
            assert request(origin, "/", credential)[0] == 404
            assert request(origin, "/assets/dashboard.js", credential)[0] == 404
            after_restart = wait_for("collector reporting after restart", lambda: state("ok"))
            assert after_restart["app_history"]["window"] == "52w"
            assert after_restart["app_history"]["bucket_ms"] == 7 * 24 * 3_600_000
            assert "x" in app_history(after_restart)
            assert incidents()["incidents"] == saved_incidents
            saved = wait_for("queued measurements made while the vault was down", lambda: [
                sample for sample in history("test-app") if offline_since + 350 < sample["sampled_at_ms"] < back_at - 350
            ])
            assert 1 <= len(saved) <= 5
            assert any(sample["sampled_at_ms"] == before_restart for sample in history("test-app"))
            assert request(origin, "/api/v1/history/test-node/test-app?limit=1001", credential)[0] == 400
            with Probes.lock:
                assert Probes.counts["app"] > Probes.counts["download"] >= 2
                assert Probes.counts["app"] > Probes.counts["upload"] >= 2
            collector.close()

            def stale():
                current = state("unknown")
                return current if current and current["servers"][0]["reporting"] == "stale" else None

            expired = wait_for("silent collector to become unconfirmed", stale)
            assert all(check["value"] is None for check in expired["servers"][0]["checks"])
            assert expired["issues"][0]["scope"] == "reporting"
            print("headless vault, independent sampling, persisted/replayed history, and stale collector: OK", flush=True)


if __name__ == "__main__":
    main()
