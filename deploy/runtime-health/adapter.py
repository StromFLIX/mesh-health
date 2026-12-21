"""Private, read-only health endpoints for Temporal, its schedule, and Pullup."""

import asyncio
import json
import os
import re
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from temporalio.api.workflowservice.v1 import ListWorkflowExecutionsRequest
from temporalio.client import Client
from temporalio.service import RPCError

UP, UNKNOWN, DOWN = 200, 424, 503
UTC = timezone.utc
SUCCESS_WINDOW = timedelta(hours=25)
RPC_TIMEOUT = timedelta(seconds=2)


async def recent_schedule_success(workflow, namespace, schedule_id, now):
    if not re.fullmatch(r"[a-zA-Z0-9._-]+", schedule_id):
        return UNKNOWN, "Temporal schedule ID is invalid."
    cutoff = (now - SUCCESS_WINDOW).isoformat()
    # Trigger-now actions share TemporalScheduledById with calendar actions.
    # Filter by close time rather than start time, and ignore other schedules.
    request = ListWorkflowExecutionsRequest(
        namespace=namespace,
        page_size=1,
        query=(f"TemporalScheduledById = '{schedule_id}' AND ExecutionStatus = 'Completed' "
               f"AND CloseTime >= '{cutoff}' AND CloseTime <= '{now.isoformat()}'"),
    )
    while True:
        result = await workflow.list_workflow_executions(request, timeout=RPC_TIMEOUT)
        if result.executions:
            return UP, "A run completed successfully in the last 25 hours."
        if not result.next_page_token:
            return DOWN, "No successful run in the last 25 hours."
        request.next_page_token = result.next_page_token


async def temporal_check(schedule=False):
    endpoint = os.environ.get("TEMPORAL_ADDRESS", "temporal:7233")
    namespace = os.environ.get("TEMPORAL_NAMESPACE", "finstrom-v2")
    client = await Client.connect(endpoint, namespace=namespace, lazy=True)
    if not schedule:
        healthy = await client.service_client.check_health(timeout=RPC_TIMEOUT)
        return (UP, "Temporal frontend is serving.") if healthy else (DOWN, "Temporal frontend is not serving.")

    schedule_id = os.environ.get("TEMPORAL_SCHEDULE_ID", "degiro-daily")
    return await recent_schedule_success(client.workflow_service, namespace, schedule_id, datetime.now(UTC))


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def pullup_check():
    token = os.environ.get("COOLIFY_READ_TOKEN", "")
    base = os.environ.get("COOLIFY_URL", "http://coolify:8080")
    app = os.environ.get("PULLUP_UUID", "")
    origin = urlsplit(base)
    if not token:
        return UNKNOWN, "A read-only Coolify token has not been configured."
    if (origin.scheme not in ("http", "https") or not origin.hostname or origin.username
            or origin.password or origin.path not in ("", "/") or origin.query or origin.fragment
            or (origin.scheme == "http" and origin.hostname != "coolify")
            or not re.fullmatch(r"[a-z0-9]{20,32}", app)):
        return UNKNOWN, "Coolify health probe configuration is invalid."
    request = Request(f"{base.rstrip('/')}/api/v1/applications/{app}", headers={
        "Accept": "application/json", "Authorization": f"Bearer {token}",
    })
    try:
        with build_opener(NoRedirect).open(request, timeout=3) as response:
            app_status = json.loads(response.read(256 * 1024)).get("status")
    except (OSError, ValueError, AttributeError):
        return UNKNOWN, "Could not read Pullup health from Coolify."
    if app_status == "running:healthy":
        return UP, "Pullup's container health check passed."
    if app_status in ("running:unknown", "starting", "starting:unknown", "running:starting") or not app_status:
        return UNKNOWN, "Coolify has not confirmed Pullup's container health."
    return DOWN, "Coolify reports Pullup is not healthy."


def evaluate(path):
    if path == "/pullup":
        return pullup_check()
    if path not in ("/temporal", "/degiro-daily"):
        return 404, "Unknown health endpoint."
    try:
        return asyncio.run(asyncio.wait_for(temporal_check(path == "/degiro-daily"), 7))
    except (RPCError, OSError, RuntimeError, TimeoutError) as error:
        # Do not log upstream error messages, credentials, or workflow payloads.
        print(f"{path} upstream failure: {type(error).__name__}", flush=True)
        if path == "/temporal":
            return DOWN, "Could not confirm Temporal readiness."
        return UNKNOWN, "Could not read recent workflow completions from Temporal."


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        status, message = evaluate(self.path)
        body = json.dumps({"status": status, "detail": message}).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        if self.path in ("/temporal", "/degiro-daily", "/pullup"):
            super().log_message(fmt, *args)


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 8080), Handler).serve_forever()
