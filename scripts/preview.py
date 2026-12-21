#!/usr/bin/env python3
"""Generate offline, clearly labeled dashboard previews from the shipped frontend."""
import argparse
import base64
import json
from datetime import datetime, timezone
from pathlib import Path

FRONTEND = Path(__file__).resolve().parents[1] / "frontend"
TIME = int(datetime(2026, 1, 14, 14, 32, 8, tzinfo=timezone.utc).timestamp() * 1000)
HOUR = 3_600_000
WINDOWS = {"24h": (24 * HOUR, HOUR // 2), "7d": (7 * 24 * HOUR, 6 * HOUR),
           "30d": (30 * 24 * HOUR, 24 * HOUR), "52w": (52 * 7 * 24 * HOUR, 7 * 24 * HOUR)}


def check(ident, label, kind, value, *, warning=None):
    result = dict(id=ident, label=label, kind=kind, value=value, health="ok",
                  http_status=200 if kind == "application" else None, sampled_at_ms=TIME - 2000)
    if warning:
        result.update(health="degraded", detail=warning)
    return result


def metric(ident, label, value, warning=None):
    return check(ident.replace("_", "-"), label, ident, value, warning=warning)


def app(ident, label, value, warning=None):
    return check(ident, label, "application", value, warning=warning)


def application(ident, name, *checks):
    return [dict(check, application=dict(id=ident, name=name)) for check in checks]


def app_history(apps, window):
    duration, step = WINDOWS[window]
    first = (TIME - duration) // step * step
    count = (TIME - first) // step + 1
    for app in apps:
        series = ["o"] * count
        # Sample past incidents are kept even when the application has recovered.
        incidents = {
            "gitea": [(-34, "xxx"), (-10, "w")],
            "registry": [(-24, "www")],
            "grafana": [(-19, "ww")],
            "paperless": [(-35, "wwwww")],
            "syncthing": [(-23, "...?..")],
            "backup": [(-49, "...............")],
            "adguard": [(-30, "ww")],
            "home-assistant": [(-44, "www"), (-12, "www")],
            "mqtt": [(-22, "ww")],
            "uptime": [(-50, ".........................")],
        }
        for offset, marks in incidents.get(app["id"], []):
            start = round(count * (1 + offset / 50))
            for index, mark in enumerate(marks, start):
                if 0 <= index < count - 1:
                    series[index] = mark
        if app["health"] in ("down", "degraded"):
            series[-3:] = list("xxx" if app["health"] == "down" else "www")
        app["history"] = "".join(series)
    return dict(window=window, first_bucket_at_ms=first, bucket_ms=step, bucket_count=count)


def server(ident, location, checks):
    return dict(id=ident, name=ident, location=location, reporting="fresh", last_report_at_ms=TIME - 2000,
                health="degraded" if any(c["health"] == "degraded" for c in checks) else "ok", checks=checks)


def sample_snapshot(incidents, window):
    servers = [
        server("forge-01", "Workshop · Compute", [
            metric("cpu", "CPU", 42), metric("memory", "Memory", 58),
            metric("temperature", "Temperature", 92 if incidents else 62,
                   "Measured 92°C; above the 90°C limit." if incidents else None),
            metric("disk_space", "Disk used", 61), metric("disk_io", "Disk busy", 14),
            metric("fan", "Fan speed", 1920),
            app("gitea", "Gitea", 38), app("build-runner", "Build runner", 61),
            app("registry", "Container registry", 42),
            *application("observability", "Observability", app("grafana", "Grafana", 27),
                         app("prometheus", "Prometheus", 31), app("loki", "Loki", 47)),
            app("metrics", "Metrics gateway", 19), app("auth", "Identity service", 55),
            app("webhook", "Webhook relay", 25), app("deploy", "Deploy service", 39),
        ]),
        server("archive-nas", "Utility room · Storage", [
            metric("cpu", "CPU", 17), metric("memory", "Memory", 64), metric("temperature", "Temperature", 46),
            metric("disk_space", "Disk used", 73), metric("disk_io", "Disk busy", 26),
            metric("fan", "Fan speed", 1080),
            *application("immich", "Immich",
                         app("immich", "Web UI", 842 if incidents else 94,
                             "Measured 842 ms; above the 500 ms limit." if incidents else None),
                         app("immich-api", "API", 41)),
            app("paperless", "Paperless", 77), app("syncthing", "Syncthing", 53),
            app("files", "File browser", 22), app("backup", "Backup service", 31),
            app("jellyfin", "Jellyfin", 69), app("minio", "Object storage", 20),
            app("docs", "Document index", 46),
        ]),
        server("edge-pi", "Network cabinet · Edge", [
            metric("cpu", "CPU", 9), metric("memory", "Memory", 34), metric("temperature", "Temperature", 51),
            metric("disk_space", "Disk used", 26), metric("download", "Download", 238),
            metric("upload", "Upload", 48),
            app("adguard", "AdGuard Home", 12), app("mqtt", "MQTT bridge", 9),
            app("home-assistant", "Home Assistant", 24), app("zigbee", "Zigbee gateway", 16),
            app("reverse-proxy", "Reverse proxy", 7), app("uptime", "Uptime relay", 18),
            app("ntp", "Time service API", 11), app("tunnel", "Tunnel monitor", 28),
        ]),
    ]
    issues = [
        dict(scope="application" if c["kind"] == "application" else "server", health=c["health"],
             server_id=s["id"], check_id=c["id"],
             title=" · ".join(filter(None, (s["name"], c.get("application", {}).get("name"), c["label"]))),
             detail=c["detail"])
        for s in servers for c in s["checks"] if c["health"] != "ok"
    ]
    history = app_history((c for s in servers for c in s["checks"] if c["kind"] == "application"), window)
    past = [
        ("edge-pi", "home-assistant", "Home Assistant", 379, 374, "Health endpoint returned HTTP 503."),
        ("archive-nas", "paperless", "Paperless", 876, 865, "Response time exceeded the configured limit."),
        ("forge-01", "grafana", "Observability · Grafana", 1611, 1607, "Health endpoint timed out."),
        ("forge-01", "temperature", "Temperature", 2588, 2581, "Temperature exceeded 90°C."),
    ]
    incident_history = dict(window_days=7, incidents=[
        dict(server_id=server_id, check_id=check_id, title=f"{server_id} · {label}", detail=detail,
             health="down" if check_id in ("home-assistant", "grafana") else "degraded",
             occurrences=3 if check_id == "paperless" else 1,
             first_seen_at_ms=TIME - first * 60_000, recovered_at_ms=TIME - recovered * 60_000)
        for server_id, check_id, label, first, recovered, detail in past
    ])
    return dict(generated_at_ms=TIME, health="degraded" if issues else "ok", servers=servers,
                issues=issues, app_history=history, incident_history=incident_history)


def inline_html(incidents, window):
    html = (FRONTEND / "index.html").read_text(encoding="utf-8")
    assets = FRONTEND / "assets"
    font = base64.b64encode((assets / "public-sans.woff2").read_bytes()).decode("ascii")
    favicon = base64.b64encode((assets / "icon.svg").read_bytes()).decode("ascii")
    license_text = (assets / "OFL-Public-Sans.txt").read_text(encoding="utf-8")
    css = (assets / "dashboard.css").read_text(encoding="utf-8").replace(
        './public-sans.woff2', f'data:font/woff2;base64,{font}')
    css = f"/* Bundled font license:\n{license_text}\n*/\n{css}"
    js = (assets / "dashboard.js").read_text(encoding="utf-8").replace("</script", "<\\/script")
    snapshot = json.dumps(sample_snapshot(incidents, window), ensure_ascii=False).replace("<", "\\u003c")
    return (html.replace('data-mode="live"', 'data-mode="demo"')
            .replace('href="./assets/icon.svg"', f'href="data:image/svg+xml;base64,{favicon}"')
            .replace('<link rel="stylesheet" href="./assets/dashboard.css">', f'<style>\n{css}</style>')
            .replace('<script defer src="./assets/qrcode.js"></script>',
                     '<script>\n/* ' + (assets / "MIT-qrcode.txt").read_text(encoding="utf-8") + ' */\n'
                     + (assets / "qrcode.js").read_text(encoding="utf-8") + '</script>')
            .replace('<script type="module" src="./assets/dashboard.js"></script>',
                     f'<script type="application/json" id="preview-snapshot">{snapshot}</script>\n'
                     f'  <script type="module">\n{js}</script>'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="Directory for the two standalone HTML previews")
    parser.add_argument("--window", choices=WINDOWS, default="24h", help="Demo history window")
    args = parser.parse_args()
    out = args.output
    out.mkdir(parents=True, exist_ok=True)
    for name, incidents in [("needs-attention", True), ("all-good", False)]:
        path = out / f"mesh-health-{name}.html"
        path.write_text(inline_html(incidents, args.window), encoding="utf-8")
        print(path)


if __name__ == "__main__":
    main()
