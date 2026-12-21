import unittest
from datetime import datetime, timedelta, timezone
from unittest.mock import patch

from temporalio.api.enums.v1 import WorkflowExecutionStatus as Status
from temporalio.api.schedule.v1 import ScheduleActionResult

from adapter import DOWN, UNKNOWN, UP, pullup_check, result_for_slot, schedule_actions_by_time


class HealthTests(unittest.TestCase):
    due = datetime(2026, 12, 21, 22, 56, tzinfo=timezone.utc)

    def test_missing_and_running(self):
        for status in (None, Status.WORKFLOW_EXECUTION_STATUS_RUNNING):
            with self.subTest(status=status):
                self.assertEqual(result_for_slot(self.due, self.due + timedelta(minutes=59), status)[0], UNKNOWN)
                self.assertEqual(result_for_slot(self.due, self.due + timedelta(hours=1), status)[0], DOWN)

    def test_success_and_failure(self):
        completed = Status.WORKFLOW_EXECUTION_STATUS_COMPLETED
        failed = Status.WORKFLOW_EXECUTION_STATUS_FAILED
        self.assertEqual(result_for_slot(self.due, self.due, completed, self.due)[0], UP)
        self.assertEqual(result_for_slot(self.due, self.due, completed, self.due + timedelta(hours=2))[0], DOWN)
        self.assertEqual(result_for_slot(self.due, self.due, failed)[0], DOWN)

    def test_manual_action_does_not_match_expected_slot(self):
        action = ScheduleActionResult()
        action.schedule_time.FromDatetime(self.due - timedelta(hours=3))
        action.start_workflow_result.run_id = "manual-run"
        self.assertNotIn(self.due, schedule_actions_by_time([action]))
        action.schedule_time.FromDatetime(self.due)
        self.assertIn(self.due, schedule_actions_by_time([action]))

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
