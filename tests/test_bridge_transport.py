"""Exercise real IMAP and SMTP sockets against a local STARTTLS fixture."""

import socketserver
import ssl
import tempfile
import threading
import unittest
from contextlib import contextmanager
from datetime import UTC, datetime, timedelta
from pathlib import Path

from cryptography import x509
from cryptography.fernet import Fernet
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import NameOID

from bareed.imap_mail import ImapMail, remote_key
from bareed.storage import Database
from bareed.sync import Synchronizer


def certificate(root):
    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "Example Bridge")])
    now = datetime.now(UTC)
    cert = (
        x509.CertificateBuilder()
        .subject_name(name)
        .issuer_name(name)
        .public_key(key.public_key())
        .serial_number(x509.random_serial_number())
        .not_valid_before(now - timedelta(minutes=1))
        .not_valid_after(now + timedelta(hours=1))
        .add_extension(x509.BasicConstraints(ca=True, path_length=None), True)
        .sign(key, hashes.SHA256())
    )
    pem = cert.public_bytes(serialization.Encoding.PEM)
    (root / "cert.pem").write_bytes(pem)
    (root / "key.pem").write_bytes(
        key.private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()
        )
    )
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(root / "cert.pem", root / "key.pem")
    return pem.decode(), ctx


class Protocol(socketserver.StreamRequestHandler):
    def finish(self):
        super().finish()
        self.request.close()

    def line(self, data):
        self.wfile.write(data + b"\r\n")

    def secure(self):
        self.rfile.close()
        self.wfile.close()
        self.request = self.server.ctx.wrap_socket(self.request, server_side=True)
        self.setup()


class Imap(Protocol):
    def handle(self):
        self.line(b"* OK local IMAP")
        while data := self.rfile.readline():
            tag, cmd, *args = data.strip().split()
            cmd = cmd.upper()
            if cmd == b"CAPABILITY":
                self.line(b"* CAPABILITY IMAP4rev1 STARTTLS UIDPLUS MOVE")
            elif cmd == b"STARTTLS":
                self.line(tag + b" OK begin TLS")
                self.secure()
                continue
            elif cmd == b"LOGIN":
                self.server.login_tls = isinstance(self.request, ssl.SSLSocket)
            elif cmd == b"LIST":
                self.line(b'* LIST () "/" "INBOX"')
            elif cmd in (b"SELECT", b"EXAMINE"):
                self.line(b"* 1 EXISTS")
                self.line(b"* OK [UIDVALIDITY 42] valid")
            elif cmd == b"UID" and args[0].upper() == b"SEARCH":
                self.line(b"* SEARCH 7")
            elif cmd == b"UID" and args[0].upper() == b"FETCH":
                flags = b"\\Seen" if getattr(self.server, "seen", False) else b""
                if b"BODY.PEEK[]" in data.upper():
                    raw = b"From: Bills <bills@example.test>\r\nSubject: Invoice-07.pdf\r\n\r\nAmount due"
                    self.line(
                        b"* 1 FETCH (UID 7 FLAGS ("
                        + flags
                        + b') INTERNALDATE "10-Dec-2026 08:00:00 +0000" BODY[] {'
                        + str(len(raw)).encode()
                        + b"}"
                    )
                    self.line(raw + b")")
                else:
                    self.line(b"* 1 FETCH (UID 7 FLAGS (" + flags + b"))")
            elif cmd == b"UID" and args[0].upper() == b"STORE":
                self.server.seen = True
                self.line(b"* 1 FETCH (UID 7 FLAGS (\\Seen))")
            elif cmd == b"LOGOUT":
                self.line(b"* BYE closing")
                self.line(tag + b" OK logged out")
                break
            self.line(tag + b" OK completed")


class Smtp(Protocol):
    def handle(self):
        self.line(b"220 local SMTP")
        while data := self.rfile.readline():
            cmd = data.split()[0].upper()
            if cmd == b"EHLO":
                self.line(b"250-localhost")
                self.line(b"250-STARTTLS")
                if getattr(self.server, "future_release", False):
                    cutoff = (datetime.now(UTC) + timedelta(days=7)).strftime("%Y-%m-%dT%H:%M:%SZ")
                    self.line(b"250-FUTURERELEASE 604800 " + cutoff.encode())
                self.line(b"250 AUTH PLAIN")
            elif cmd == b"MAIL":
                self.server.envelope = data.strip()
                self.line(b"250 OK")
            elif cmd == b"STARTTLS":
                self.line(b"220 begin TLS")
                self.secure()
            elif cmd == b"AUTH":
                self.server.login_tls = isinstance(self.request, ssl.SSLSocket)
                self.line(b"235 authenticated")
            elif cmd == b"DATA":
                self.line(b"354 send data")
                chunks = []
                while (line := self.rfile.readline()) not in (b".\r\n", b""):
                    chunks.append(line)
                self.server.message = b"".join(chunks)
                self.line(b"250 accepted")
            else:
                self.line(b"250 OK")


@contextmanager
def endpoint(handler, ctx):
    with socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler) as server:
        server.ctx = ctx
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            yield server
        finally:
            server.shutdown()
            t.join()


class BridgeTransportTest(unittest.TestCase):
    def test_starttls_both_directions_with_pinned_certificate(self):
        with tempfile.TemporaryDirectory() as root:
            pem, ctx = certificate(Path(root))
            with endpoint(Imap, ctx) as imap, endpoint(Smtp, ctx) as smtp:
                provider = ImapMail(
                    {
                        "provider": "proton",
                        "email": "local@example.test",
                        "username": "local",
                        "password": "local-fixture",
                        "imapHost": "127.0.0.1",
                        "smtpHost": "127.0.0.1",
                        "imapPort": imap.server_address[1],
                        "smtpPort": smtp.server_address[1],
                        "certificate": pem,
                        "imapTls": "STARTTLS",
                        "smtpTls": "STARTTLS",
                    }
                )
                with provider.session() as c:
                    self.assertEqual(provider.folders(c)[0]["role"], "inbox")
                    key = remote_key("INBOX", 42, 7)
                    self.assertEqual(provider.apply(c, key, {"type": "mark read"}, {}), key)
                provider.send(
                    {
                        "to": "local-recipient@example.test",
                        "subject": "Transport test",
                        "body": "Local fixture",
                    }
                )
                self.assertTrue(imap.login_tls)
                self.assertTrue(smtp.login_tls)
                self.assertIn(b"Subject: Transport test", smtp.message)
                scheduled = {
                    "to": "local-recipient@example.test",
                    "subject": "Hold test",
                    "body": "Later",
                    "deferUntil": (datetime.now(UTC) + timedelta(hours=1)).isoformat(),
                }
                with self.assertRaisesRegex(ValueError, "does not offer"):
                    provider.send(scheduled)
                self.assertIn(b"Subject: Transport test", smtp.message)
                smtp.future_release = True
                provider.send(scheduled)
                self.assertRegex(smtp.envelope, rb"HOLDFOR=\d+")
                self.assertIn(b"Subject: Hold test", smtp.message)

    def test_offline_rule_reaches_imap_after_restart(self):
        with tempfile.TemporaryDirectory() as root:
            pem, ctx = certificate(Path(root))
            with endpoint(Imap, ctx) as imap:
                key = Fernet.generate_key()
                store = Database(Path(root) / "mail", key)
                aid = store.add_account(
                    {
                        "provider": "proton",
                        "email": "local@example.test",
                        "username": "local",
                        "password": "fixture",
                        "imapHost": "127.0.0.1",
                        "smtpHost": "127.0.0.1",
                        "imapPort": imap.server_address[1],
                        "smtpPort": 1025,
                        "certificate": pem,
                        "imapTls": "STARTTLS",
                        "smtpTls": "STARTTLS",
                    }
                )
                sync = Synchronizer(store)
                sync.sync_account(aid)
                with store.connect(True) as db:
                    db.execute("UPDATE accounts SET paused=1 WHERE id=?", (aid,))
                    item = db.execute("SELECT id,remote FROM messages WHERE account=?", (aid,)).fetchone()
                    msg = store.message(db, aid, item["id"])
                    self.assertEqual(msg["body"]["content"], "Amount due")
                    rule = {
                        "name": "Read invoices",
                        "enabled": True,
                        "stop": True,
                        "mode": "all",
                        "exceptions": [],
                        "conditions": [{"field": "subject", "op": "wildcard", "value": "invoice-??.pdf"}],
                        "actions": [{"type": "mark read"}],
                    }
                    db.execute("INSERT INTO rules VALUES(?,?,?,?)", (aid, "invoice", 1, store.pack(rule)))
                    store.run_rules(db, aid, msg)
                    store.save_message(db, aid, item["remote"], msg)
                    self.assertTrue(msg["isRead"])
                sync.sync_account(aid)
                self.assertFalse(getattr(imap, "seen", False))
                reopened = Database(Path(root) / "mail", key)
                with reopened.connect(True) as db:
                    db.execute("UPDATE accounts SET paused=0 WHERE id=?", (aid,))
                Synchronizer(reopened).sync_account(aid)
                self.assertTrue(imap.seen)
                with reopened.connect() as db:
                    self.assertEqual(db.execute("SELECT COUNT(*) FROM queue").fetchone()[0], 0)
