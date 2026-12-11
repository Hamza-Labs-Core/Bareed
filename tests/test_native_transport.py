"""Local protocol fixtures for the native Graph sync stream."""

import unittest
from unittest.mock import Mock, patch

import requests

import desktop_transport as transport


class GraphDeltaTest(unittest.TestCase):
    def run_pages(self, results, cursor):
        adapter = Mock()
        adapter.req.side_effect = results
        events = []
        with patch.object(transport, "emit", events.append):
            transport.sync_graph(adapter, None, [{"id": "inbox", "role": "inbox"}], {"inbox": cursor})
        return adapter, events

    def test_incremental_deletion_keeps_unchanged_messages(self):
        adapter, events = self.run_pages(
            [
                {"value": [{"id": "a", "@removed": {}}], "@odata.nextLink": "next"},
                {"value": [{"id": "b", "isRead": True}], "@odata.deltaLink": "new"},
            ],
            "old",
        )
        self.assertEqual([call.args[2] for call in adapter.req.call_args_list], ["old", "next"])
        self.assertIn({"removed": "a", "folder": "inbox"}, events)
        self.assertFalse(any("end" in event for event in events))
        self.assertEqual(events[-1], {"cursor": "inbox", "value": "new"})

    def test_expired_cursor_finishes_full_folder_before_checkpoint(self):
        response = requests.Response()
        response.status_code = 410
        adapter, events = self.run_pages(
            [
                requests.HTTPError(response=response),
                {
                    "value": [{"id": "new-message", "flag": {"flagStatus": "flagged"}}],
                    "@odata.deltaLink": "new",
                },
            ],
            "expired",
        )
        self.assertTrue(adapter.req.call_args.args[2].endswith("/messages/delta"))
        self.assertTrue(next(event["message"] for event in events if "message" in event)["flagged"])
        self.assertEqual(events[-2:], [{"end": "inbox"}, {"cursor": "inbox", "value": "new"}])
