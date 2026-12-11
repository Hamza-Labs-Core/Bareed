import json
import smtplib
import tempfile
import threading
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from contextlib import nullcontext
from datetime import UTC, datetime, timedelta
from unittest.mock import Mock, patch

import requests
from cryptography.fernet import Fernet
from urllib3.exceptions import MaxRetryError, NewConnectionError

from bareed.delivery import send_draft
from bareed.graph import GraphMail
from bareed.imap_mail import DeliveryUncertain, ImapMail
from bareed.storage import Database


def response(code, content=b""):
    result = requests.Response()
    result.status_code = code
    result._content = content
    return result


class ScheduledDeliveryTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.store = Database(tmp.name, Fernet.generate_key())
        self.aid = self.store.add_account({"provider": "imap", "email": "me@example.test"})
        self.draft = {
            "subject": "Later",
            "to": "a@example.test",
            "cc": "",
            "bcc": "",
            "body": "Hi",
            "attachments": [],
        }
        self.replace(self.draft)

    def replace(self, draft):
        with self.store.connect(True) as db:
            db.execute(
                "INSERT OR REPLACE INTO items VALUES(?, 'drafts', 'one', ?)",
                (self.aid, self.store.pack(draft)),
            )

    def schedule(self):
        when = datetime.now(UTC) + timedelta(days=1)
        send_draft(self.store, self.aid, "one", None, when=when, local=True)
        with self.store.connect(True) as db:
            db.execute("UPDATE scheduled SET due=0")

    def test_throttling_respects_graph_retry_after_across_workers(self):
        self.schedule()
        refusal = response(429)
        refusal.headers["Retry-After"] = "300"
        provider = Mock()
        provider.return_value.send.side_effect = requests.HTTPError(response=refusal)
        start = time.time()
        with self.assertRaises(requests.HTTPError):
            send_draft(self.store, self.aid, "one", provider, due=True)
        with self.store.connect() as db:
            self.assertGreaterEqual(db.execute("SELECT due FROM scheduled").fetchone()[0], start + 300)
        send_draft(self.store, self.aid, "one", provider, due=True)
        provider.return_value.send.assert_called_once()

    def test_completion_cannot_overwrite_replacement_draft(self):
        for failure in (False, True):
            with self.subTest(failure=failure):
                self.schedule()
                replacement = dict(self.draft, body="A new draft with the same ID")

                def submit(draft, replacement=replacement, failure=failure):
                    self.replace(replacement)
                    if failure:
                        raise ConnectionError("lost connection before submission")

                provider = Mock()
                provider.return_value.send.side_effect = submit
                with self.assertRaises(ConnectionError) if failure else nullcontext():
                    send_draft(self.store, self.aid, "one", provider, due=True)
                with self.store.connect() as db:
                    self.assertEqual(
                        self.store.unpack(db.execute("SELECT data FROM items").fetchone()[0]), replacement
                    )
                    self.assertIsNone(db.execute("SELECT due FROM scheduled").fetchone())

    def test_two_workers_share_one_submission(self):
        self.schedule()
        started = threading.Event()
        release = threading.Event()

        def submit(draft):
            started.set()
            if not release.wait(5):
                self.fail("Second scheduler did not finish while submission was in flight")

        provider = Mock()
        provider.return_value.send.side_effect = submit
        with ThreadPoolExecutor(max_workers=1) as pool:
            first = pool.submit(send_draft, self.store, self.aid, "one", provider, due=True)
            try:
                self.assertTrue(started.wait(5))
                send_draft(self.store, self.aid, "one", provider, due=True)
            finally:
                release.set()
            first.result(timeout=5)
        provider.return_value.send.assert_called_once()

    def test_pause_before_claim_leaves_schedule_intact(self):
        self.schedule()
        old_account = self.store.account(self.aid)
        with self.store.connect(True) as db:
            db.execute("UPDATE accounts SET paused=1")
        transport = Mock()
        with (
            patch.object(self.store, "account", return_value=old_account),
            self.assertRaisesRegex(ValueError, "Reconnect"),
        ):
            send_draft(self.store, self.aid, "one", transport, due=True)
        transport.assert_not_called()
        with self.store.connect() as db:
            self.assertEqual(db.execute("SELECT due FROM scheduled").fetchone()[0], 0)

    def test_smtp_close_failure_after_acceptance_does_not_retry(self):
        self.schedule()
        account = dict(
            self.store.account(self.aid),
            smtpTls="TLS",
            smtpHost="smtp.example.test",
            smtpPort=465,
            username="a",
            password="fixture",
        )
        with patch("bareed.imap_mail.smtplib.SMTP_SSL") as connect:
            smtp = connect.return_value
            smtp.send_message.return_value = {}
            smtp.close.side_effect = OSError("socket close failed")
            provider = Mock(return_value=ImapMail(account))
            send_draft(self.store, self.aid, "one", provider, due=True)
            smtp.send_message.assert_called_once()
        with self.store.connect() as db:
            self.assertIsNone(db.execute("SELECT * FROM scheduled").fetchone())
            self.assertIsNone(db.execute("SELECT * FROM items").fetchone())

    def test_graph_prepares_timed_reply_and_submits_empty_body(self):
        client = requests.Session()
        self.addCleanup(client.close)
        graph = GraphMail(self.store, {})
        graph.session = Mock(return_value=nullcontext(client))
        when = (datetime.now(UTC) + timedelta(days=1)).isoformat()
        with patch.object(
            client,
            "send",
            side_effect=[response(201, b'{"id":"draft/id"}'), response(200, b"{}"), response(202)],
        ) as send:
            graph.send(dict(self.draft, deferUntil=when, replyRemote="message/id", replyMethod="replyAll"))
        create, update, submit = [call.args[0] for call in send.call_args_list]
        self.assertTrue(create.url.endswith("/me/messages/message%2Fid/createReplyAll"))
        self.assertEqual(json.loads(create.body)["message"]["body"]["content"], self.draft["body"])
        self.assertEqual(update.method, "PATCH")
        self.assertEqual(
            json.loads(update.body)["singleValueExtendedProperties"],
            [{"id": "SystemTime 0x3FEF", "value": when}],
        )
        self.assertTrue(submit.url.endswith("/me/messages/draft%2Fid/send"))
        self.assertIsNone(submit.body)
        self.assertEqual(submit.headers["Content-Length"], "0")

    def test_unsupported_international_address_is_editable(self):
        self.replace(dict(self.draft, to="δοκιμή@example.test"))
        self.schedule()
        account = dict(
            self.store.account(self.aid),
            smtpTls="TLS",
            smtpHost="smtp.example.test",
            smtpPort=465,
            username="a",
            password="fixture",
        )
        with patch("bareed.imap_mail.smtplib.SMTP_SSL") as connect:
            connect.return_value.send_message.side_effect = smtplib.SMTPNotSupportedError(
                "SMTPUTF8 is unavailable"
            )
            with self.assertRaisesRegex(ValueError, "SMTPUTF8"):
                send_draft(self.store, self.aid, "one", Mock(return_value=ImapMail(account)), due=True)
        with self.store.connect() as db:
            saved = self.store.unpack(db.execute("SELECT data FROM items").fetchone()[0])
            self.assertNotIn("delivery", saved)
            self.assertIn("SMTPUTF8", saved["scheduleError"])
            self.assertIsNone(db.execute("SELECT * FROM scheduled").fetchone())

    def test_smtp_rejects_expired_or_malformed_hold_before_submission(self):
        account = dict(
            self.store.account(self.aid),
            smtpTls="TLS",
            smtpHost="smtp.example.test",
            smtpPort=465,
            username="a",
            password="fixture",
        )
        mail = ImapMail(account)
        now = datetime.now(UTC)
        target = (now + timedelta(minutes=2)).isoformat()
        day = (now + timedelta(days=1)).isoformat()
        with patch("bareed.imap_mail.smtplib.SMTP_SSL") as connect:
            smtp = connect.return_value
            smtp.has_extn.return_value = True
            for limits in (
                "60 " + day,
                "86400 " + now.isoformat(),
                "86400 invalid",
                "86400 2030-01-01T00:00:00",
                "1000000000 " + day,
            ):
                with self.subTest(limits=limits), self.assertRaises(ValueError):
                    smtp.esmtp_features = {"futurerelease": limits}
                    mail.send(dict(self.draft, deferUntil=target))
            smtp.send_message.assert_not_called()

    def test_unexpected_graph_success_requires_review(self):
        client = Mock()
        client.request.return_value = response(200, b"{}")
        graph = GraphMail(self.store, {})
        graph.session = Mock(return_value=nullcontext(client))
        with self.assertRaises(DeliveryUncertain):
            graph.send(self.draft)

    def test_outlook_retries_connection_refusal_but_never_replays_an_ambiguous_post(self):
        graph = GraphMail(self.store, self.store.account(self.aid))
        client = Mock()
        graph.session = lambda: nullcontext(client)
        refused = requests.ConnectionError(
            MaxRetryError(None, "/sendMail", NewConnectionError(None, "refused"))
        )
        self.schedule()
        client.request.side_effect = [refused, response(202)]
        provider = Mock(return_value=graph)
        with self.assertRaises(requests.ConnectionError):
            send_draft(self.store, self.aid, "one", provider, due=True)
        with self.store.connect(True) as db:
            self.assertGreater(db.execute("SELECT due FROM scheduled").fetchone()[0], time.time())
            db.execute("UPDATE scheduled SET due=0")
        send_draft(self.store, self.aid, "one", provider, due=True)
        with self.store.connect() as db:
            self.assertIsNone(db.execute("SELECT 1 FROM items WHERE kind='drafts'").fetchone())
        self.replace(self.draft)
        self.schedule()
        client.request.side_effect = requests.ReadTimeout("response lost")
        with self.assertRaises(DeliveryUncertain):
            send_draft(self.store, self.aid, "one", provider, due=True)
        with self.store.connect() as db:
            self.assertIsNone(db.execute("SELECT 1 FROM scheduled").fetchone())
            self.assertTrue(self.store.unpack(db.execute("SELECT data FROM items").fetchone()[0])["delivery"])

    def test_failed_deferred_reply_cleanup_survives_offline_and_ambiguous_send_keeps_draft(self):
        graph = GraphMail(self.store, self.store.account(self.aid))
        client = Mock()
        graph.session = lambda: nullcontext(client)
        draft = dict(self.draft, deferUntil="2035-01-01T00:00:00Z", replyRemote="source", replyMethod="reply")
        client.request.side_effect = [
            response(201, b'{"id":"created/id"}'),
            response(400),
            requests.ConnectionError("offline"),
        ]
        with self.assertRaises(requests.HTTPError):
            graph.send(draft)
        with self.store.connect() as db:
            self.assertEqual(
                db.execute("SELECT id FROM items WHERE kind='failedReply'").fetchone()[0], "created/id"
            )
        client.request.side_effect = [response(204)]
        graph.cleanup_failed_replies(client)
        method, url = client.request.call_args.args
        self.assertEqual(method, "DELETE")
        self.assertTrue(url.endswith("/me/mailFolders/drafts/messages/created%2Fid"))
        with self.store.connect() as db:
            self.assertIsNone(db.execute("SELECT id FROM items WHERE kind='failedReply'").fetchone())
        client.reset_mock()
        client.request.side_effect = [
            response(201, b'{"id":"created/id"}'),
            response(200),
            requests.ReadTimeout(),
        ]
        with self.assertRaises(DeliveryUncertain):
            graph.send(draft)
        self.assertEqual([call.args[0] for call in client.request.call_args_list], ["POST", "PATCH", "POST"])
