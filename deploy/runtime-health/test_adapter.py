import unittest
from datetime import datetime, timezone
from unittest.mock import AsyncMock, patch

from temporalio.api.workflowservice.v1 import ListWorkflowExecutionsResponse

from adapter import DOWN, UNKNOWN, UP, pullup_check, recent_schedule_success


class ScheduleTests(unittest.IsolatedAsyncioTestCase):
    now = datetime(2026, 12, 21, 10, 30, tzinfo=timezone.utc)

    async def test_recent_manual_completion_counts(self):
        workflow = AsyncMock()
        response = ListWorkflowExecutionsResponse()
        response.executions.add().execution.workflow_id = "degiro-daily-2026-12-21T10:06:41Z"
        workflow.list_workflow_executions.return_value = response
        self.assertEqual((await recent_schedule_success(workflow, "finstrom-v2", "degiro-daily", self.now))[0], UP)
        request = workflow.list_workflow_executions.call_args.args[0]
        self.assertEqual(request.namespace, "finstrom-v2")
        self.assertEqual(request.query, "TemporalScheduledById = 'degiro-daily' AND ExecutionStatus = 'Completed' "
                         "AND CloseTime >= '2026-12-20T09:30:00+00:00' AND CloseTime <= '2026-12-21T10:30:00+00:00'")

    async def test_no_recent_success(self):
        workflow = AsyncMock()
        workflow.list_workflow_executions.side_effect = [
            ListWorkflowExecutionsResponse(next_page_token=b"next"),
            ListWorkflowExecutionsResponse(),
        ]
        self.assertEqual((await recent_schedule_success(workflow, "finstrom-v2", "degiro-daily", self.now))[0], DOWN)
        self.assertEqual(workflow.list_workflow_executions.call_count, 2)
        self.assertEqual(workflow.list_workflow_executions.call_args.args[0].next_page_token, b"next")

    async def test_invalid_schedule_id_is_not_sent(self):
        workflow = AsyncMock()
        self.assertEqual((await recent_schedule_success(workflow, "finstrom-v2", "bad'id", self.now))[0], UNKNOWN)
        workflow.list_workflow_executions.assert_not_called()


class HealthTests(unittest.TestCase):
    @patch.dict("os.environ", {"COOLIFY_URL": "http://coolify:8080", "PULLUP_UUID": "a" * 24, "COOLIFY_READ_TOKEN": "test"})
    @patch("adapter.build_opener")
    def test_pullup_reads_container_health_not_http_success(self, opener):
        read = opener.return_value.open.return_value.__enter__.return_value.read
        for status, expected in (("running:healthy", UP), ("running:unknown", UNKNOWN), ("running:unhealthy", DOWN)):
            read.return_value = ('{"status":"' + status + '"}').encode()
            self.assertEqual(pullup_check()[0], expected)
        opener.return_value.open.side_effect = OSError
        self.assertEqual(pullup_check()[0], UNKNOWN)


if __name__ == "__main__":
    unittest.main()
