import base64
import re
import tempfile
import unittest
from contextlib import nullcontext
from datetime import UTC, datetime
from pathlib import Path
from unittest.mock import Mock, patch
from urllib.parse import parse_qs, urlsplit

from cryptography.fernet import Fernet
from imapclient.exceptions import IMAPClientAbortError, IMAPClientError

from bareed.app import create_app
from bareed.graph import GraphMail
from bareed.imap_mail import ImapMail, ReviewNeeded, read_mime, remote_key, tls_context
from bareed.imap_oauth import begin, get_token
from bareed.rules import evaluate, validate
from bareed.storage import Database
from bareed.sync import Synchronizer


def rule(pattern="*Invoice-??.pdf*", action=None):
    return {
        "name": "Bills",
        "mode": "all",
        "conditions": [{"field": "subject", "op": "wildcard", "value": pattern}],
        "exceptions": [],
        "actions": action or [{"type": "mark read"}, {"type": "move", "value": "Bills"}],
        "enabled": True,
        "stop": True,
    }


def mail():
    return {
        "subject": "Re: INVOICE-12.pdf received",
        "folder": "Inbox",
        "body": {"content": "Payment accepted"},
        "from": {"emailAddress": {"address": "bill@example.org"}},
        "isRead": False,
        "categories": [],
        "receivedDateTime": "2026-12-01T00:00:00Z",
    }


class LocalMailTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.key = Fernet.generate_key()
        self.app = create_app(self.tmp.name, self.key)
        self.s = self.app.extensions["store"]
        self.c = self.app.test_client()
        self.c.get("/unlock", query_string={"ticket": self.s.launch_tickets.dumps("test-session")})
        token = re.search(r'name="bareed-token" content="([^"]+)', self.c.get("/").text)[1]
        self.headers = {"X-Bareed": token}
        boxes = [{"name": f, "role": f.lower(), "id": f} for f in ("Inbox", "Bills")]
        self.a = self.s.add_account({"provider": "imap", "email": "test@example.org"}, boxes)

    def post(self, route, d):
        return self.c.post("/api/" + self.a + route, json=d, headers=self.headers)

    def messages(self, folder="Bills"):
        return self.c.get("/api/" + self.a + "/mail", query_string={"folder": folder}).json

    def ingest(self, remote="r1", m=None):
        with self.s.connect(True) as db:
            self.s.ingest(db, self.a, remote, m or mail(), True)

    def test_offline_replay_and_restart(self):
        self.ingest()
        self.assertEqual(self.post("/rules", rule()).status_code, 200)
        self.post("/sync", {"paused": True})
        mid = self.messages("Inbox")[0]["id"]
        self.assertEqual(self.post("/rules/run", {"message": mid}).json["trace"][0]["reason"], "Matched")
        self.assertEqual(len(self.messages("Inbox")), 1)
        self.post("/rules/run", {"message": mid, "apply": True})
        self.assertTrue(self.messages()[0]["isRead"])
        # A stale pull cannot roll back queued local changes or execute the rule twice.
        self.ingest()
        reopened = Database(self.tmp.name, self.key)
        worker = Synchronizer(reopened)
        provider = Mock()
        provider.apply.side_effect = lambda c, r, a, m: r
        worker.drain(self.a, provider, None)
        provider.apply.assert_not_called()
        self.post("/sync", {"paused": False})
        worker.drain(self.a, provider, None)
        self.assertEqual([x.args[2]["type"] for x in provider.apply.call_args_list], ["mark read", "move"])
        worker.drain(self.a, provider, None)
        self.assertEqual(provider.apply.call_count, 2)
        self.assertEqual(self.c.get("/api/" + self.a + "/activity").json["queue"], [])

    def test_blocked_action_preserves_order_but_other_messages_sync(self):
        self.post("/rules", rule())
        self.ingest("r1")
        self.ingest("r2")
        seen = []

        def apply(c, r, a, m):
            seen.append((r, a["type"]))
            if r == "r1":
                raise OSError("Offline")
            return r

        provider = Mock()
        provider.apply.side_effect = apply
        self.app.extensions["sync"].drain(self.a, provider, None)
        self.assertEqual(seen, [("r1", "mark read"), ("r2", "mark read"), ("r2", "move")])
        pending = self.c.get("/api/" + self.a + "/activity").json["queue"]
        self.assertEqual(len(pending), 2)
        self.assertEqual(pending[0]["error"], "Offline")

    def test_preview_and_folder_counts(self):
        self.ingest()
        self.post("/rules", rule())
        preview = self.post("/rules/folder", {"folder": "Inbox"}).json
        self.assertEqual(preview, {"checked": 1, "matched": 1})
        self.assertEqual(self.messages(), [])
        self.post("/rules/folder", {"folder": "Inbox", "apply": True})
        self.assertEqual(len(self.messages()), 1)
        other = self.c.get("/api/sample/mail/" + self.messages()[0]["id"])
        self.assertEqual(other.status_code, 404)

    def test_all_any_exceptions_order_and_literal_punctuation(self):
        r = rule()
        m = mail()
        self.assertEqual(evaluate([r, r], m)["trace"][1]["reason"], "Skipped by an earlier stop")
        for subject in ["Invoice-1.pdf", "Invoice-123.pdf", "Invoice-12Xpdf"]:
            self.assertEqual(evaluate([r], dict(m, subject=subject))["actions"], [])
        r["conditions"].append({"field": "sender", "op": "ends with", "value": "@other.org"})
        self.assertFalse(evaluate([r], m)["actions"])
        r["mode"] = "any"
        self.assertTrue(evaluate([r], m)["actions"])
        r["exceptions"] = [{"field": "body", "op": "contains", "value": "accepted"}]
        self.assertEqual(evaluate([r], m)["trace"][0]["reason"], "An exception matched")
        with self.assertRaises(ValueError):
            validate(dict(r, conditions=[]))

    def test_cached_content_and_queue_are_encrypted(self):
        self.post("/rules", rule())
        self.ingest()
        with self.s.connect() as db:
            db.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        data = Path(self.s.path).read_bytes()
        for secret in [b"bill@example.org", b"Payment accepted", b"Invoice-??", b"mark read"]:
            self.assertNotIn(secret, data)

    def test_uid_validity_stops_wrong_message_update(self):
        c = Mock()
        c.select_folder.return_value = {b"UIDVALIDITY": 11}
        a = ImapMail({"provider": "imap"})
        with self.assertRaises(ReviewNeeded):
            a.apply(c, remote_key("Inbox", 10, 1), {"type": "mark read"}, mail())
        c.add_flags.assert_not_called()

    def test_imap_move_remaps_uid_and_flags_require_ack(self):
        c = Mock()
        c.select_folder.return_value = {b"UIDVALIDITY": 10}
        c.fetch.return_value = {1: {b"UID": 1}}
        c.move.return_value = b"[COPYUID 50 1 19] Completed"
        a = ImapMail({"provider": "imap"})
        self.assertEqual(
            a.apply(c, remote_key("Inbox", 10, 1), {"type": "move", "value": "Bills"}, mail()),
            remote_key("Bills", 50, 19),
        )
        c.add_flags.return_value = {1: ()}
        with self.assertRaises(ReviewNeeded):
            a.apply(c, remote_key("Inbox", 10, 1), {"type": "mark read"}, mail())

    def test_graph_replay_of_acknowledged_move(self):
        graph = GraphMail(self.s, {})
        graph.req = Mock(return_value={"parentFolderId": "Bills"})
        self.assertEqual(graph.apply(None, "abc", {"type": "move", "value": "Bills"}, mail()), "abc")
        self.assertEqual(graph.req.call_count, 1)
        self.assertEqual(graph.req.call_args.args[1], "GET")

    def test_proton_only_uses_local_bridge(self):
        with self.assertRaisesRegex(ValueError, "on this computer"):
            tls_context({"provider": "proton", "imapHost": "example.org", "smtpHost": "localhost"})

    def test_mime_text_rules_and_formatted_privacy(self):
        msg = read_mime(
            b"Subject: Example\r\nContent-Type: text/html; charset=utf-8\r\n\r\n"
            b"<p>Order <b>confirmed</b></p><img src='https://example.org/open'>",
            datetime.now(UTC),
        )
        self.assertIn("Order confirmed", msg["body"]["content"])
        self.assertIn("<b>confirmed</b>", msg["html"])
        self.assertNotIn("<img", msg["html"])

    def test_write_requires_local_page_token(self):
        self.assertEqual(self.c.post("/api/" + self.a + "/rules", json=rule()).status_code, 403)

    def test_unlocked_browser_is_required_and_ticket_is_single_use(self):
        other = self.app.test_client()
        self.assertEqual(other.get("/api/accounts").status_code, 401)
        ticket = self.s.launch_tickets.dumps("another-launch")
        self.assertEqual(other.get("/unlock", query_string={"ticket": ticket}).status_code, 302)
        self.assertEqual(other.get("/unlock", query_string={"ticket": ticket}).status_code, 403)
        self.assertEqual(other.get("/api/accounts").status_code, 200)

    @patch("bareed.app.public_client")
    def test_outlook_callback_identifies_account_when_microsoft_only_returns_subject(self, public_client):
        msal = public_client.return_value
        msal.initiate_auth_code_flow.return_value = {"state": "test", "auth_uri": "https://example.test/"}
        msal.acquire_token_by_auth_code_flow.return_value = {
            "access_token": "test",
            "id_token_claims": {"sub": "signed-in-subject", "preferred_username": "test@example.org"},
        }
        msal.get_accounts.return_value = [
            {"local_account_id": "other-subject", "username": "test@example.org", "home_account_id": "other"},
            {
                "local_account_id": "signed-in-subject",
                "username": "test@example.org",
                "home_account_id": "correct",
            },
        ]
        start = self.c.post(
            "/api/accounts",
            json={"provider": "outlook", "clientId": "00000000-0000-4000-8000-000000000001"},
            headers=self.headers,
        )
        self.assertEqual(start.status_code, 200)
        response = self.c.get("/auth/callback", query_string={"state": "test", "code": "test"})
        self.assertEqual(response.status_code, 302)
        account_id = parse_qs(urlsplit(response.location).query)["account"][0]
        self.assertEqual(self.s.account(account_id)["homeId"], "correct")

    def test_oauth_imap_flow_uses_pkce_and_keeps_credentials_on_server(self):
        url, state, session = begin(
            {},
            {
                "clientId": "test",
                "clientSecret": "private",
                "scope": "mail offline_access",
                "authorizeUrl": "https://example.org/oauth/authorize",
                "tokenUrl": "https://example.org/oauth/token",
            },
        )
        self.addCleanup(session.close)
        query = parse_qs(urlsplit(url).query)
        self.assertEqual(query["state"], [state])
        self.assertEqual(query["code_challenge_method"], ["S256"])
        self.assertNotIn("private", url)

    def test_full_graph_resync_prunes_vanished_mail_after_last_page(self):
        self.ingest("old")
        g = GraphMail(self.s, {})
        g.req = Mock(
            side_effect=[
                {
                    "value": [dict(mail(), id="new", parentFolderId="Inbox")],
                    "@odata.nextLink": "https://graph.microsoft.com/v1.0/next",
                },
                {"value": [], "@odata.deltaLink": "https://graph.microsoft.com/v1.0/delta"},
            ]
        )
        g.pull(self.s, self.a, None, {"id": "Inbox", "role": "inbox"})
        with self.s.connect() as db:
            self.assertEqual(
                [r[0] for r in db.execute("SELECT remote FROM messages WHERE account=?", (self.a,))], ["new"]
            )
            cursor = db.execute("SELECT data FROM cursors WHERE account=?", (self.a,)).fetchone()
            self.assertTrue(self.s.unpack(cursor[0]).endswith("/delta"))

    def test_conflict_resolution_adopts_server_copy(self):
        self.post("/rules", rule())
        self.ingest()
        adapter = Mock()
        adapter.apply.side_effect = ReviewNeeded("UID changed")
        self.app.extensions["sync"].drain(self.a, adapter, None)
        job = self.c.get("/api/" + self.a + "/activity").json["queue"][0]
        adapter.server_message.return_value = mail()
        from contextlib import nullcontext

        adapter.session.return_value = nullcontext(None)
        with patch("bareed.app.provider", return_value=adapter):
            self.assertEqual(self.post("/activity/" + str(job["id"]) + "/resolve", {}).status_code, 200)
        self.assertEqual(len(self.messages("Inbox")), 1)
        self.assertFalse(self.c.get("/api/" + self.a + "/activity").json["queue"])

    def test_deleted_move_target_can_be_reviewed_and_rule_can_be_disabled(self):
        self.post("/rules", rule(action=[{"type": "move", "value": "Bills"}]))
        self.ingest()
        with self.s.connect(True) as db:
            db.execute(
                "UPDATE accounts SET folders=? WHERE id=?",
                (self.s.pack([{"id": "Inbox", "role": "inbox", "name": "Inbox"}]), self.a),
            )
        disabled = dict(self.s.rules(self.a)[0], enabled=False)
        self.assertEqual(self.post("/rules", disabled).status_code, 200)
        self.assertEqual(self.post("/rules", dict(disabled, enabled=True)).status_code, 400)
        adapter = Mock()
        adapter.apply.side_effect = IMAPClientAbortError("connection closed")
        worker = self.app.extensions["sync"]
        worker.drain(self.a, adapter, None)
        with self.s.connect(True) as db:
            self.assertEqual(db.execute("SELECT state FROM queue").fetchone()[0], "pending")
            db.execute("UPDATE queue SET due=0")
        adapter.apply.side_effect = IMAPClientError("[TRYCREATE] no such mailbox")
        worker.drain(self.a, adapter, None)
        job = self.c.get("/api/" + self.a + "/activity").json["queue"][0]
        self.assertEqual(job["state"], "review")
        adapter.session.return_value = nullcontext(None)
        adapter.server_message.return_value = mail()
        with patch("bareed.app.provider", return_value=adapter):
            self.assertEqual(self.post(f"/activity/{job['id']}/resolve", {}).status_code, 200)
        self.assertEqual(len(self.messages("Inbox")), 1)

    def test_unknown_charset_and_case_normalized_server_flags(self):
        adapter = ImapMail({"provider": "imap"})
        client = Mock()
        adapter.folders = Mock(return_value=[{"id": "Inbox", "role": "inbox"}])
        raw = b"Content-Type: text/html; charset=unknown-999\r\n\r\n<p>payment \xff</p>"
        keyword = b"bareed-" + base64.b32encode(b"Bills").rstrip(b"=").lower()
        client.select_folder.return_value = {b"UIDVALIDITY": 10, b"PERMANENTFLAGS": (keyword,)}
        client.fetch.return_value = {
            3: {b"BODY[]": raw, b"FLAGS": (keyword,), b"INTERNALDATE": datetime.now(UTC)}
        }
        client.search.return_value = [3]
        adapter.pull(self.s, self.a, client, adapter.folders(client)[0])
        self.assertEqual(self.messages("Inbox")[0]["categories"], ["Bills"])
        remote = remote_key("Inbox", 10, 3)
        client.add_flags.return_value = {3: (keyword,)}
        self.assertEqual(adapter.apply(client, remote, {"type": "categorize", "value": "Bills"}, {}), remote)
        restored = adapter.server_message(client, remote)
        self.assertEqual(restored["categories"], ["Bills"])
        self.assertIn("payment", restored["html"])
        self.assertIn("payment", restored["body"]["content"])

    def test_public_oauth_refresh_omits_secret(self):
        aid = self.s.add_account(
            {
                "provider": "imap",
                "email": "user@example.org",
                "clientId": "fixture",
                "clientSecret": "",
                "tokenUrl": "https://example.test/token",
                "oauthToken": {"expires_at": 0, "refresh_token": "fixture"},
            }
        )
        with patch("bareed.imap_oauth.OAuth2Session") as factory:
            refresh = factory.return_value.__enter__.return_value.refresh_token
            refresh.return_value = {"access_token": "new", "refresh_token": "fixture"}
            self.assertEqual(get_token(self.s, self.s.account(aid)), "new")
            self.assertNotIn("client_secret", refresh.call_args.kwargs)

    def test_proton_label_rule_reads_membership_before_import_and_uses_one_message(self):
        adapter = ImapMail({"provider": "imap"})
        adapter.a = {"provider": "proton"}
        self.a = self.s.add_account({"provider": "proton", "email": "test@example.org"})
        client = Mock()
        adapter.session = lambda: nullcontext(client)
        label = "Labels/Bills"
        client.list_folders.return_value = [((), b"/", label), ((), b"/", "INBOX")]
        membership = {label: [7], "INBOX": [2]}
        selected = ""

        def select(folder, readonly=False):
            nonlocal selected
            selected = folder
            return {b"UIDVALIDITY": 10}

        client.select_folder.side_effect = select
        client.search.side_effect = lambda criteria: membership[selected]
        flags = set()

        def fetch(ids, fields):
            raw = b"Subject: invoice\r\nMessage-ID: <mail@test>\r\n\r\nAmount due"
            return {
                i: {
                    b"FLAGS": tuple(flags),
                    b"UID": i,
                    **(
                        {b"BODY[]": raw, b"INTERNALDATE": datetime.now(UTC)}
                        if "BODY.PEEK[]" in fields
                        else {}
                    ),
                }
                for i in ids
                if i in membership[selected]
            }

        client.fetch.side_effect = fetch

        def add(ids, values):
            flags.update(v.encode() for v in values)
            return {ids[0]: tuple(flags)}

        client.add_flags.side_effect = add
        self.post(
            "/rules",
            dict(
                rule(action=[{"type": "mark read"}]),
                conditions=[{"field": "category", "op": "equals", "value": label}],
            ),
        )
        worker = self.app.extensions["sync"]
        with patch("bareed.sync.provider", return_value=adapter):
            worker.sync_account(self.a)
            worker.sync_account(self.a)
            inbox = self.messages("INBOX")
            self.assertEqual(inbox, self.messages(label))
            self.assertEqual(len(inbox), 1)
            self.assertTrue(inbox[0]["isRead"])
            self.assertEqual(inbox[0]["categories"], [label])
            self.assertEqual(self.post("/rules/folder", {"folder": label}).json["matched"], 1)
            with self.s.connect() as db:
                self.assertEqual(
                    db.execute("SELECT COUNT(*) FROM messages WHERE account=?", (self.a,)).fetchone()[0], 1
                )
            client.list_folders.return_value.append(((), b"/", "All Mail"))
            membership["All Mail"] = [12]
            worker.sync_account(self.a)
            path = "/api/" + self.a + "/mail"
            search = self.c.get(path, query_string={"everywhere": "1", "q": "invoice"})
            self.assertEqual(search.json, inbox)
            self.assertEqual(len(self.c.get(path + "/" + inbox[0]["id"] + "/conversation").json), 1)
            self.assertEqual(self.messages(label), inbox)
            membership[label] = []
            worker.sync_account(self.a)
            self.assertEqual(self.messages(label), [])
            self.assertEqual(self.messages("INBOX")[0]["categories"], [])
            self.post("/mail/" + inbox[0]["id"] + "/action", {"type": "categorize", "value": label})
            worker.drain(self.a, adapter, client)
            client.copy.assert_called_once_with([2], label)
            client.move.assert_not_called()


if __name__ == "__main__":
    unittest.main()
