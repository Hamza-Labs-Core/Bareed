import tempfile
import unittest
from contextlib import nullcontext
from datetime import UTC, datetime
from unittest.mock import Mock, patch

from cryptography.fernet import Fernet
from flask import Flask, request
from requests import HTTPError, Response

from bareed import calendars
from bareed.recurrence import prepare, visible
from bareed.storage import Database


class CalendarAccessTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.store = Database(tmp.name, Fernet.generate_key())
        self.aid = self.store.add_account({"provider": "outlook", "email": "first@example.test"})
        app = Flask(__name__)
        calendars.register(app, self.store, lambda: request.get_json())
        app.add_url_rule("/api/<aid>/agenda", "agenda", lambda aid: calendars.agenda(self.store, aid))
        app.register_error_handler(ValueError, lambda e: ({"error": str(e)}, 400))
        self.client = app.test_client()
        self.graph = Mock()
        self.graph.session.return_value = nullcontext("client")
        transport = patch("bareed.calendars.GraphMail", return_value=self.graph)
        transport.start()
        self.addCleanup(transport.stop)
        self.path = "/api/" + self.aid
        self.shared = {"id": "family", "canViewPrivateItems": True, "name": "Family"}
        self.private = {"id": "event", "subject": "Private event"}

    def prime(self):
        self.graph.pages.side_effect = [[self.shared], [self.private]]
        self.assertEqual(self.client.get(self.path + "/calendars").status_code, 200)
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").json["items"], [self.private])

    def test_private_access_downgrade_evicts_details_during_transient_outage(self):
        self.prime()
        self.graph.pages.side_effect = [[dict(self.shared, canViewPrivateItems=False)], OSError("offline")]
        self.client.get(self.path + "/calendars")
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").json["items"], [])

    def test_delayed_graph_reply_cannot_restore_private_data_after_downgrade(self):
        self.prime()

        def interleaved(client, path, params):
            if path == "/me/calendars":
                return [dict(self.shared, canViewPrivateItems=False)]
            self.assertEqual(self.client.get(self.path + "/calendars").status_code, 200)
            return [self.private]

        self.graph.pages.side_effect = interleaved
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").status_code, 409)
        self.graph.pages.side_effect = OSError("offline")
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").json["items"], [])

    def test_catalog_denial_clears_calendar_data_only_for_the_affected_account(self):
        self.prime()
        other = self.store.add_account({"provider": "outlook", "email": "second@example.test"})
        with self.store.connect(True) as db:
            for aid, kind in [(self.aid, "calendar"), (self.aid, "drafts"), (other, "calendar:family")]:
                db.execute(
                    "INSERT INTO items VALUES(?,?,?,?)", (aid, kind, "event", self.store.pack(self.private))
                )
        self.graph.pages.side_effect = OSError("offline")
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").json["items"], [self.private])
        response = Response()
        response.status_code = 403
        self.graph.pages.side_effect = HTTPError(response=response)
        self.assertEqual(self.client.get(self.path + "/calendars").status_code, 403)
        with self.store.connect() as db:
            self.assertEqual(
                {(r["account"], r["kind"]) for r in db.execute("SELECT account,kind FROM items")},
                {(self.aid, "drafts"), (other, "calendar:family")},
            )

    def test_personal_invitation_roles_and_existing_permissions(self):
        self.graph.pages.return_value = [{"id": "primary", "isDefaultCalendar": True, "canShare": True}]
        self.client.get(self.path + "/calendars")
        path = self.path + "/calendar-access"
        invalid = self.client.post(
            path, json={"email": "user@example.test", "role": "delegateWithPrivateEventAccess"}
        )
        self.assertEqual(invalid.status_code, 400)
        self.graph.req.assert_not_called()
        self.assertEqual(self.client.patch(path, json={"id": "perm/x", "role": "none"}).status_code, 200)
        self.graph.req.assert_called_once_with(
            "client", "PATCH", "/me/calendar/calendarPermissions/perm%2Fx", json={"role": "none"}
        )

    def test_revoked_calendar_view_removes_only_that_calendar(self):
        self.prime()
        response = Response()
        response.status_code = 404
        self.graph.pages.side_effect = HTTPError(response=response)
        self.assertEqual(self.client.get(self.path + "/agenda?calendar=family").status_code, 404)
        self.assertEqual([c["id"] for c in calendars.catalog(self.store, self.aid)], ["default"])
        with self.store.connect() as db:
            self.assertIsNone(
                db.execute(
                    "SELECT id FROM items WHERE account=? AND kind='calendar:family'", (self.aid,)
                ).fetchone()
            )


class GraphRecurrenceRangeTests(unittest.TestCase):
    def test_interval_counts_from_first_matching_month(self):
        # Microsoft's example starts Aug 29, after the first Thursday in August.
        master = {
            "id": "series",
            "start": {"dateTime": "2017-08-29T14:00:00", "timeZone": "Eastern Standard Time"},
            "end": {"dateTime": "2017-08-29T15:00:00", "timeZone": "Eastern Standard Time"},
        }
        prepare(
            master,
            {
                "pattern": {"type": "relativeMonthly", "daysOfWeek": ["thursday"], "interval": 2},
                "range": {"type": "numbered", "numberOfOccurrences": 2},
            },
        )
        events = list(visible(master, datetime(2017, 8, 1, tzinfo=UTC), datetime(2018, 2, 1, tzinfo=UTC)))
        self.assertEqual([e["occurrenceDate"] for e in events], ["2017-09-07", "2017-11-02"])
        self.assertEqual(events[0]["start"]["dateTime"], "2017-09-07T18:00:00")
