"""Private, read-only health endpoints for Temporal, its schedule, and Pullup."""

import asyncio
import json
import os
import re
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from temporalio.api.enums.v1 import WorkflowExecutionStatus as Status
from temporalio.api.workflowservice.v1 import (
    DescribeScheduleRequest,
    DescribeWorkflowExecutionRequest,
    ListScheduleMatchingTimesRequest,
)
from temporalio.client import Client
from temporalio.service import RPCError, RPCStatusCode

UP, UNKNOWN, DOWN = 200, 424, 503
UTC = timezone.utc
RUN_GRACE = timedelta(hours=1)
RPC_TIMEOUT = timedelta(seconds=2)


def result_for_slot(due, now, status, closed=None):
    if status == Status.WORKFLOW_EXECUTION_STATUS_COMPLETED:
        if closed is not None and closed > due + RUN_GRACE:
            return DOWN, "Scheduled run finished after its one-hour deadline."
        return UP, "Scheduled run completed."
    if status in (
        Status.WORKFLOW_EXECUTION_STATUS_FAILED,
        Status.WORKFLOW_EXECUTION_STATUS_CANCELED,
        Status.WORKFLOW_EXECUTION_STATUS_TERMINATED,
        Status.WORKFLOW_EXECUTION_STATUS_TIMED_OUT,
    ):
        return DOWN, "Scheduled run did not complete successfully."
    if now >= due + RUN_GRACE:
        return DOWN, "No successful scheduled run within the one-hour deadline."
    return UNKNOWN, "Scheduled run is not yet due to finish."


def schedule_actions_by_time(actions):
    return {
        a.schedule_time.ToDatetime(tzinfo=UTC): a.start_workflow_result
        for a in actions
        if a.HasField("schedule_time") and a.start_workflow_result.run_id
    }


async def temporal_check(schedule=False):
    endpoint = os.environ.get("TEMPORAL_ADDRESS", "temporal:7233")
    namespace = os.environ.get("TEMPORAL_NAMESPACE", "finstrom-v2")
    client = await Client.connect(endpoint, namespace=namespace, lazy=True)
    if not schedule:
        healthy = await client.service_client.check_health(timeout=RPC_TIMEOUT)
        return (UP, "Temporal frontend is serving.") if healthy else (DOWN, "Temporal frontend is not serving.")

    workflow = client.workflow_service
    schedule_id = os.environ.get("TEMPORAL_SCHEDULE_ID", "degiro-daily")
    try:
        d = await workflow.describe_schedule(
            DescribeScheduleRequest(namespace=namespace, schedule_id=schedule_id), timeout=RPC_TIMEOUT
        )
    except RPCError as error:
        if error.status == RPCStatusCode.NOT_FOUND:
            return DOWN, "Temporal schedule is missing."
        raise
    if d.schedule.state.paused or d.info.invalid_schedule_error:
        return DOWN, "Temporal schedule is paused or invalid."
    now = datetime.now(UTC)
    beginning = max(now - timedelta(days=14), d.info.create_time.ToDatetime(tzinfo=UTC))
    if beginning >= now:
        return UNKNOWN, "Waiting for the first scheduled run."
    request = ListScheduleMatchingTimesRequest(namespace=namespace, schedule_id=schedule_id)
    request.start_time.FromDatetime(beginning)
    request.end_time.FromDatetime(now)
    times = await workflow.list_schedule_matching_times(request, timeout=RPC_TIMEOUT)
    due_times = [item.ToDatetime(tzinfo=UTC) for item in times.start_time]
    if not due_times:
        return UNKNOWN, "Waiting for the first scheduled run."

    # Temporal returns exact calendar times including its deterministic jitter.
    # Trigger-now actions also appear in recent_actions, but do not match a due time.
    runs = schedule_actions_by_time(d.info.recent_actions)
    due = max(due_times)
    execution = runs.get(due)
    if execution is None and d.info.recent_actions:
        recent = [item.schedule_time.ToDatetime(tzinfo=UTC) for item in d.info.recent_actions]
        if len(recent) >= 10 and due < min(recent):
            return UNKNOWN, "Scheduled run is outside Temporal's recent-action history."
    if execution is None:
        return result_for_slot(due, now, None)
    description = await workflow.describe_workflow_execution(
        DescribeWorkflowExecutionRequest(namespace=namespace, execution=execution), timeout=RPC_TIMEOUT
    )
    info = description.workflow_execution_info
    closed = info.close_time.ToDatetime(tzinfo=UTC) if info.HasField("close_time") else None
    return result_for_slot(due, now, info.status, closed)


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
        return UNKNOWN, "Could not read the schedule or workflow status from Temporal."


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
