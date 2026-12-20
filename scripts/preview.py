#!/usr/bin/env python3
"""Generate offline, clearly labeled dashboard previews from the shipped frontend."""
import argparse
import base64
import json
from datetime import datetime, timezone
from pathlib import Path

FRONTEND = Path(__file__).resolve().parents[1] / "frontend"
TIME = int(datetime(2026, 1, 14, 14, 32, 8, tzinfo=timezone.utc).timestamp() * 1000)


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


def server(ident, location, checks):
    return dict(id=ident, name=ident, location=location, reporting="fresh", last_report_at_ms=TIME - 2000,
                health="degraded" if any(c["health"] == "degraded" for c in checks) else "ok", checks=checks)


def sample_snapshot(incidents):
    servers = [
        server("forge-01", "Workshop · Compute", [
            metric("cpu", "CPU", 42), metric("memory", "Memory", 58),
            metric("temperature", "Temperature", 92 if incidents else 62,
                   "Measured 92°C; warning above 90°C." if incidents else None),
            metric("disk_space", "Disk used", 61), metric("disk_io", "Disk busy", 14),
            metric("fan", "Fan speed", 1920),
            app("gitea", "Gitea", 38), app("build-runner", "Build runner", 61),
        ]),
        server("archive-nas", "Utility room · Storage", [
            metric("cpu", "CPU", 17), metric("memory", "Memory", 64), metric("temperature", "Temperature", 46),
            metric("disk_space", "Disk used", 73), metric("disk_io", "Disk busy", 26),
            metric("fan", "Fan speed", 1080),
            app("immich", "Immich", 842 if incidents else 94,
                "Responded in 842 ms; warning above 500 ms." if incidents else None),
            app("paperless", "Paperless", 77),
        ]),
        server("edge-pi", "Network cabinet · Edge", [
            metric("cpu", "CPU", 9), metric("memory", "Memory", 34), metric("temperature", "Temperature", 51),
            metric("disk_space", "Disk used", 26), metric("download", "Download", 238),
            metric("upload", "Upload", 48),
            app("adguard", "AdGuard Home", 12), app("mqtt", "MQTT bridge", 9),
        ]),
    ]
    issues = [
        dict(scope="application" if c["kind"] == "application" else "server", health=c["health"],
             server_id=s["id"], title=f"{s['name']} · {c['label']}", detail=c["detail"])
        for s in servers for c in s["checks"] if c["health"] != "ok"
    ]
    return dict(generated_at_ms=TIME, health="degraded" if issues else "ok", servers=servers, issues=issues)


def inline_html(incidents):
    html = (FRONTEND / "index.html").read_text(encoding="utf-8")
    assets = FRONTEND / "assets"
    font = base64.b64encode((assets / "public-sans.woff2").read_bytes()).decode("ascii")
    favicon = base64.b64encode((assets / "icon.svg").read_bytes()).decode("ascii")
    license_text = (assets / "OFL-Public-Sans.txt").read_text(encoding="utf-8")
    css = (assets / "dashboard.css").read_text(encoding="utf-8").replace(
        './public-sans.woff2', f'data:font/woff2;base64,{font}')
    css = f"/* Bundled font license:\n{license_text}\n*/\n{css}"
    js = (assets / "dashboard.js").read_text(encoding="utf-8").replace("</script", "<\\/script")
    snapshot = json.dumps(sample_snapshot(incidents), ensure_ascii=False).replace("<", "\\u003c")
    return (html.replace('data-mode="live"', 'data-mode="demo"')
            .replace('href="/assets/icon.svg"', f'href="data:image/svg+xml;base64,{favicon}"')
            .replace('<link rel="stylesheet" href="/assets/dashboard.css">', f'<style>\n{css}</style>')
            .replace('<script type="module" src="/assets/dashboard.js"></script>',
                     f'<script type="application/json" id="preview-snapshot">{snapshot}</script>\n'
                     f'  <script type="module">\n{js}</script>'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path, help="Directory for the two standalone HTML previews")
    out = parser.parse_args().output
    out.mkdir(parents=True, exist_ok=True)
    for name, incidents in [("needs-attention", True), ("all-good", False)]:
        path = out / f"mesh-health-{name}.html"
        path.write_text(inline_html(incidents), encoding="utf-8")
        print(path)


if __name__ == "__main__":
    main()
