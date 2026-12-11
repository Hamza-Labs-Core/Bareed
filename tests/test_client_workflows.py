"""Browser regressions. Run with Playwright for Python and Microsoft Edge installed."""

import tempfile
import threading
import unittest
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from unittest.mock import patch

import requests
from cryptography.fernet import Fernet
from flask import Flask, request
from werkzeug.serving import WSGIRequestHandler, make_server

from bareed.app import create_app

try:
    from playwright.sync_api import expect, sync_playwright
except ImportError:
    sync_playwright = None


class QuietHandler(WSGIRequestHandler):
    def log_request(self, *args):
        pass


@contextmanager
def serve(app):
    server = make_server("127.0.0.1", 0, app, threaded=True, request_handler=QuietHandler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


@unittest.skipUnless(sync_playwright, "Playwright for Python is required for browser checks")
class ClientWorkflows(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        pw = cls.enterClassContext(sync_playwright())
        cls.browser = pw.chromium.launch(channel="msedge")
        cls.addClassCleanup(cls.browser.close)

    def setUp(self):
        root = self.enterContext(tempfile.TemporaryDirectory())
        app = create_app(root, Fernet.generate_key())
        self.store = app.extensions["store"]
        self.store.add_account(
            {"id": "fixture", "provider": "outlook", "email": "owner@example.test"},
            [{"id": "inbox", "name": "Inbox", "role": "inbox"}],
        )
        self.base = self.enterContext(serve(app))
        self.context = self.browser.new_context(timezone_id="UTC")
        self.addCleanup(self.context.close)
        self.page = self.context.new_page()
        self.page.set_default_timeout(5000)
        self.page.on("dialog", lambda dialog: dialog.accept())
        self.page.goto(self.base + "/unlock?ticket=" + self.store.launch_tickets.dumps("test"))

    def open_calendar(self):
        self.page.locator(".app-tab[data-module=calendar]").click()
        self.page.locator("[name=calendarChoice]").wait_for()

    def test_recurrence_scope_and_start_defaults(self):
        self.open_calendar()
        p = self.page
        p.locator("[data-add=calendar]").click()
        p.get_by_label("Title", exact=True).fill("Work session")
        start = (datetime.now(UTC) + timedelta(days=2)).replace(hour=10, minute=0)
        p.get_by_label("Starts", exact=True).fill(start.strftime("%Y-%m-%dT%H:%M"))
        p.get_by_label("Ends", exact=True).fill((start + timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M"))
        p.locator("[name=repeat]").select_option("weekly")
        expect(p.locator("[name=weekday]:checked")).to_have_value(start.strftime("%A").lower())
        extra = (start + timedelta(days=1)).strftime("%A").lower()
        p.locator(f"[name=weekday][value={extra}]").check()
        start += timedelta(days=7)
        p.get_by_label("Starts", exact=True).fill(start.strftime("%Y-%m-%dT%H:%M"))
        p.get_by_label("Ends", exact=True).fill((start + timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M"))
        expect(p.locator("[name=weekday]:checked")).to_have_count(2)
        p.locator("[name=rangeType]").select_option("numbered")
        p.locator("[name=numbered]").fill("3")
        p.locator("#itemForm .send-btn").click()
        rows = p.locator("#calendarView .simple-item").filter(has_text="Work session")
        expect(rows).to_have_count(3)
        rows.nth(1).get_by_role("button", name="Edit").click()
        p.locator("#oneEvent").click()
        p.get_by_label("Title", exact=True).fill("Exception")
        p.locator("#itemForm .send-btn").click()
        expect(rows).to_have_count(2)
        rows.first.get_by_role("button", name="Edit").click()
        p.locator("#wholeSeries").click()
        p.get_by_label("Title", exact=True).fill("Renamed series")
        p.locator("#itemForm .send-btn").click()
        expect(p.locator("#calendarView .simple-item").filter(has_text="Renamed series")).to_have_count(2)
        expect(p.locator("#calendarView .simple-item").filter(has_text="Exception")).to_have_count(1)

    def schedule(self, subject, mode):
        p = self.page
        p.locator("#composeBtn").click()
        p.get_by_label("To", exact=True).fill("reader@example.test")
        p.get_by_label("Subject", exact=True).fill(subject)
        p.locator("[name=deliveryMode]").select_option(mode)
        when = (datetime.now(UTC) + timedelta(days=2)).replace(second=0, microsecond=0)
        p.locator("[name=when]").fill(when.strftime("%Y-%m-%dT%H:%M"))
        p.locator("#composeForm [value=send]").click()
        return when

    def test_local_schedule_is_readonly_until_canceled(self):
        p = self.page
        self.schedule("Send this later", "local")
        expect(p.locator("#dialog")).not_to_be_visible()
        p.locator("#drafts").click()
        row = p.locator("#dialog .simple-item").filter(has_text="Send this later")
        row.get_by_role("button", name="Open").click()
        expect(p.get_by_label("Subject", exact=True)).not_to_be_editable()
        p.locator("#closeDialog").click()
        p.locator("#drafts").click()
        row.get_by_role("button", name="Cancel schedule").click()
        expect(row.get_by_role("button", name="Cancel schedule")).to_have_count(0)
        row.get_by_role("button", name="Open").click()
        expect(p.get_by_label("Subject", exact=True)).to_be_editable()

    def test_graph_sharing_and_server_delivery(self):
        graph = Flask("fixture")
        permissions = {}
        submissions = []

        @graph.get("/me/calendars")
        def calendars():
            return {
                "value": [
                    {"id": "primary", "name": "Calendar", "canEdit": True, "isDefaultCalendar": True},
                    {"id": "team", "name": "Team", "canEdit": True, "canShare": True},
                ]
            }

        @graph.get("/me/calendar/calendarView")
        @graph.get("/me/calendars/team/calendarView")
        def agenda():
            return {"value": []}

        @graph.route("/me/calendars/team/calendarPermissions", methods=["GET", "POST"])
        def shares():
            if request.method == "GET":
                return {"value": list(permissions.values())}
            permissions["perm"] = dict(
                request.json, id="perm", allowedRoles=["read", "write"], isRemovable=True
            )
            return permissions["perm"], 201

        @graph.route("/me/calendars/team/calendarPermissions/perm", methods=["PATCH", "DELETE"])
        def change_share():
            if request.method == "DELETE":
                permissions.pop("perm")
                return "", 204
            permissions["perm"]["role"] = request.json["role"]
            return permissions["perm"]

        @graph.post("/me/sendMail")
        def send():
            if request.json["message"]["subject"] == "Retry locally":
                return {
                    "error": {"code": "ErrorInvalidProperty", "message": "Deferred delivery rejected."}
                }, 400
            submissions.append(request.json["message"])
            return "", 202

        url = self.enterContext(serve(graph))
        self.enterContext(patch("bareed.graph.BASE", url))
        self.enterContext(patch("bareed.graph.GraphMail.session", lambda _self: requests.Session()))
        p = self.page
        p.goto(self.base + "/?account=fixture")
        self.open_calendar()
        p.locator("[name=calendarChoice]").select_option("team")
        p.locator("#sharing").click()
        p.get_by_label("Recipient", exact=True).fill("reader@example.test")
        p.get_by_role("button", name="Send sharing invitation").click()
        expect(p.locator("#dialog .simple-item")).to_contain_text("reader@example.test")
        p.locator("[name=role0]").select_option("write")
        with p.expect_response(lambda r: "/calendar-access" in r.url and r.request.method == "GET"):
            p.locator("#saveRole0").click()
        self.assertEqual(permissions["perm"]["role"], "write")
        p.locator("#removeRole0").click()
        expect(p.locator("#dialog .simple-item")).to_have_count(0)
        self.assertFalse(permissions)
        p.locator("#closeDialog").click()
        p.locator(".app-tab[data-module=mail]").click()
        when = self.schedule("Hosted delivery", "server")
        expect(p.locator("#dialog")).not_to_be_visible()
        self.assertEqual(len(submissions), 1)
        self.assertEqual(submissions[0]["subject"], "Hosted delivery")
        props = submissions[0]["singleValueExtendedProperties"]
        self.assertEqual(datetime.fromisoformat(props[0]["value"]), when)
        self.assertEqual(props[0]["id"], "SystemTime 0x3FEF")
        self.schedule("Retry locally", "server")
        expect(p.locator("#notice")).to_contain_text("400")
        expect(p.get_by_label("Subject", exact=True)).to_have_value("Retry locally")
        p.locator("[name=deliveryMode]").select_option("local")
        p.locator("#composeForm [value=send]").click()
        expect(p.locator("#dialog")).not_to_be_visible()
        p.locator("#drafts").click()
        expect(p.locator("#dialog .simple-item")).to_have_count(1)
        expect(p.locator("#dialog .simple-item")).to_contain_text("Retry locally")
        expect(p.get_by_role("button", name="Cancel schedule")).to_be_visible()
        self.assertEqual(len(submissions), 1)
