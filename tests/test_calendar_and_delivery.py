import re
import tempfile
import unittest
from contextlib import nullcontext
from datetime import UTC, datetime, timedelta
from unittest.mock import Mock, patch

from cryptography.fernet import Fernet

from bareed.app import create_app
from bareed.graph import GraphMail
from bareed.imap_mail import DeliveryUncertain
from bareed.recurrence import prepare, visible
from bareed.storage import Database
from bareed.sync import Synchronizer


class FeatureTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        self.key = Fernet.generate_key()
        app = create_app(self.root, self.key)
        self.store = app.extensions["store"]
        self.c = app.test_client()
        self.c.get("/unlock", query_string={"ticket": self.store.launch_tickets.dumps("test")})
        token = re.search(r'name="bareed-token" content="([^"]+)', self.c.get("/").text)[1]
        self.headers = {"X-Bareed": token}
        self.aid = "sample"

    def api(self, method, path, data=None):
        result = self.c.open("/api/" + self.aid + path, method=method, json=data, headers=self.headers)
        self.assertLess(result.status_code, 300, result.json)
        return result.json

    def draft(self):
        return self.api(
            "POST", "/items/drafts", {"to": "local@example.test", "subject": "Timing", "body": "Test only"}
        )["id"]

    def schedule(self):
        iid = self.draft()
        self.api(
            "POST",
            "/send/" + iid,
            {"when": (datetime.now(UTC) + timedelta(days=1)).isoformat(), "mode": "local"},
        )
        return iid

    def due(self):
        with self.store.connect(True) as db:
            db.execute("UPDATE scheduled SET due=0 WHERE account=?", (self.aid,))
        return Synchronizer(Database(self.root, self.key))

    def test_schedule_persists_and_dispatches_once(self):
        self.schedule()
        Synchronizer(self.store).send_due()
        self.assertEqual(self.api("GET", "/mail?folder=Sent"), [])
        worker = self.due()
        worker.send_due()
        worker.send_due()
        self.assertEqual(len(self.api("GET", "/mail?folder=Sent")), 1)
        self.assertEqual(self.api("GET", "/items/drafts")["items"], [])

    def test_cancel_restores_editable_draft(self):
        iid = self.schedule()
        self.assertEqual(
            self.c.post("/api/sample/send/" + iid, json={}, headers=self.headers).status_code, 400
        )
        self.api("POST", "/drafts/" + iid + "/unschedule", {})
        self.due().send_due()
        self.assertEqual(self.api("GET", "/mail?folder=Sent"), [])
        self.assertNotIn("scheduledAt", self.api("GET", "/items/drafts")["items"][0])

    def test_definite_failure_retries_but_uncertain_submission_does_not(self):
        self.aid = self.store.add_account({"provider": "imap", "email": "local@example.test"})
        self.schedule()
        transport = Mock()
        transport.send.side_effect = [ConnectionError("offline"), DeliveryUncertain("check Sent")]
        with patch("bareed.sync.provider", return_value=transport):
            self.due().send_due()
            self.assertIn("scheduledAt", self.api("GET", "/items/drafts")["items"][0])
            worker = self.due()
            worker.send_due()
            worker.send_due()
        self.assertEqual(transport.send.call_count, 2)
        self.assertIn("delivery", self.api("GET", "/items/drafts")["items"][0])

    def test_provider_deferred_send_and_reply(self):
        g = GraphMail(self.store, {})
        g.session = Mock(return_value=nullcontext("client"))
        g.req = Mock(return_value={"id": "draft-1"})
        d = {
            "to": "a@example.test",
            "subject": "later",
            "body": "A",
            "deferUntil": "2028-04-09T12:00:00+00:00",
        }
        g.send(d)
        prop = [{"id": "SystemTime 0x3FEF", "value": d["deferUntil"]}]
        self.assertEqual(g.req.call_args.kwargs["json"]["message"]["singleValueExtendedProperties"], prop)
        g.req.reset_mock()
        g.send(dict(d, replyRemote="orig", replyMethod="replyAll"))
        self.assertEqual(
            [call.args[2] for call in g.req.call_args_list],
            ["/me/messages/orig/createReplyAll", "/me/messages/draft-1", "/me/messages/draft-1/send"],
        )
        self.assertEqual(g.req.call_args_list[1].kwargs["json"], {"singleValueExtendedProperties": prop})

    def test_graph_shared_calendar_permissions_and_routing(self):
        self.aid = self.store.add_account({"provider": "outlook", "email": "test@example.test"})
        g = Mock()
        g.session.return_value = nullcontext("client")
        g.pages.side_effect = [
            [
                {
                    "id": "own",
                    "isDefaultCalendar": True,
                    "name": "Personal",
                    "canShare": True,
                    "canEdit": True,
                },
                {"id": "family", "name": "Family", "canEdit": True, "canShare": False},
                {"id": "readonly", "name": "Read only", "canEdit": False},
            ],
            [],
        ]
        with (
            patch("bareed.calendars.GraphMail", return_value=g),
            patch("bareed.organizer.GraphMail", return_value=g),
        ):
            self.api("GET", "/calendars")
            self.api("GET", "/items/calendar?calendar=family")
            self.assertEqual(g.pages.call_args.args[1], "/me/calendars/family/calendarView")
            d = {"title": "Dinner", "start": "2026-12-22T19:00:00Z", "end": "2026-12-22T20:00:00Z"}
            g.req.return_value = {"id": "new", "subject": "Dinner"}
            self.api("POST", "/items/calendar?calendar=family", d)
            self.assertEqual(g.req.call_args.args[2], "/me/calendars/family/events")
            self.assertEqual(
                self.c.post(
                    "/api/" + self.aid + "/items/calendar?calendar=readonly", json=d, headers=self.headers
                ).status_code,
                400,
            )
            self.api("POST", "/calendar-access", {"role": "write", "email": "relative@example.test"})
            self.assertEqual(g.req.call_args.args[2], "/me/calendar/calendarPermissions")
            self.api("PATCH", "/calendar-access", {"role": "read", "id": "share"})
            self.assertEqual(g.req.call_args.args[2], "/me/calendar/calendarPermissions/share")
            self.api("DELETE", "/calendar-access", {"id": "share"})
            self.assertEqual(g.req.call_args.args[1], "DELETE")

    def test_graph_all_day_event_keeps_written_dates(self):
        self.aid = self.store.add_account({"provider": "outlook", "email": "test@example.test"})
        g = Mock()
        g.session.return_value = nullcontext("client")
        g.item_path.return_value = "/me/events"
        g.req.return_value = {"id": "new", "subject": "Holiday"}
        with patch("bareed.organizer.GraphMail", return_value=g):
            # Midnight +05:00 would become 19:00 UTC the day before if converted.
            d = {"title": "Holiday", "start": "2026-12-24T00:00:00+05:00", "end": "2026-12-27T00:00:00+05:00"}
            self.api("POST", "/items/calendar", dict(d, allDay=True))
            body = g.req.call_args.kwargs["json"]
            self.assertTrue(body["isAllDay"])
            self.assertEqual(body["start"], {"dateTime": "2026-12-24T00:00:00", "timeZone": "UTC"})
            self.assertEqual(body["end"], {"dateTime": "2026-12-27T00:00:00", "timeZone": "UTC"})
            # Timed events still go to Graph in UTC.
            self.api("POST", "/items/calendar", d)
            body = g.req.call_args.kwargs["json"]
            self.assertFalse(body["isAllDay"])
            self.assertEqual(body["start"]["dateTime"], "2026-12-23T19:00:00")
            # All-day events must run midnight to midnight.
            bad = dict(d, allDay=True, start="2026-12-24T09:00:00+05:00")
            self.assertEqual(
                self.c.post("/api/" + self.aid + "/items/calendar", json=bad, headers=self.headers).status_code,
                400,
            )

    def test_local_series_occurrence_edit_delete_and_calendar_isolation(self):
        cid = self.api("POST", "/calendars", {"name": "Family"})["id"]
        path = "/items/calendar?calendar=" + cid
        start = datetime.now(UTC).replace(microsecond=0)
        d = {
            "title": "Dinner",
            "start": start.isoformat(),
            "end": (start + timedelta(hours=1)).isoformat(),
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {"type": "numbered", "numberOfOccurrences": 3, "recurrenceTimeZone": "UTC"},
            },
        }
        iid = self.api("POST", path, d)["id"]
        copies = self.api("GET", path)["items"]
        self.assertEqual(len(copies), 3)
        self.assertTrue(all(m["seriesMasterId"] == iid for m in copies))
        self.assertFalse(any(m["id"] == iid for m in self.api("GET", "/items/calendar")["items"]))
        edited = dict(d, id=iid, title="One changed", occurrenceDate=copies[1]["occurrenceDate"])
        edited.pop("recurrence")
        self.api("POST", path, edited)
        self.api(
            "DELETE",
            "/items/calendar/" + iid + "?calendar=" + cid + "&occurrenceDate=" + copies[0]["occurrenceDate"],
            {},
        )
        self.assertCountEqual(
            [m["subject"] for m in self.api("GET", path)["items"]], ["Dinner", "One changed"]
        )
        self.api("POST", path, dict(d, id=iid, title="Whole series"))
        self.assertCountEqual(
            [m["subject"] for m in self.api("GET", path)["items"]], ["Whole series", "One changed"]
        )
        self.api("DELETE", "/items/calendar/" + iid + "?calendar=" + cid, {})
        self.assertEqual(self.api("GET", path)["items"], [])

    def test_recurrence_keeps_wall_time_across_dst(self):
        master = {
            "id": "abc",
            "start": {"dateTime": "2026-03-01T14:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-03-01T15:00:00", "timeZone": "UTC"},
        }
        prepare(
            master,
            {
                "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["sunday"]},
                "range": {
                    "type": "numbered",
                    "numberOfOccurrences": 3,
                    "recurrenceTimeZone": "America/New_York",
                },
            },
        )
        copies = list(visible(master, datetime(2026, 3, 1, tzinfo=UTC), datetime(2026, 3, 20, tzinfo=UTC)))
        self.assertEqual([m["start"]["dateTime"][11:16] for m in copies], ["14:00", "13:00", "13:00"])

    def test_monthly_yearly_and_end_date(self):
        for typ, extra, expected in [
            ("absoluteMonthly", {"dayOfMonth": 31}, ["2026-01-31", "2026-02-28"]),
            ("relativeMonthly", {"daysOfWeek": ["friday"], "index": "last"}, ["2026-01-30", "2026-02-27"]),
            ("absoluteYearly", {"dayOfMonth": 2, "month": 2}, ["2026-02-02"]),
            ("relativeYearly", {"daysOfWeek": ["monday"], "index": "second", "month": 2}, ["2026-02-09"]),
        ]:
            with self.subTest(typ=typ):
                master = {
                    "id": "abc",
                    "start": {"dateTime": "2026-01-01T10:00:00Z"},
                    "end": {"dateTime": "2026-01-01T11:00:00Z"},
                }
                prepare(
                    master,
                    {
                        "pattern": {"type": typ, "interval": 1, **extra},
                        "range": {"type": "endDate", "endDate": "2026-02-28", "recurrenceTimeZone": "UTC"},
                    },
                )
                events = list(
                    visible(master, datetime(2026, 1, 1, tzinfo=UTC), datetime(2026, 6, 1, tzinfo=UTC))
                )
                self.assertEqual([e["occurrenceDate"] for e in events], expected)
