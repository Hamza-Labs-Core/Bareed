import hashlib
import hmac
import json
import sqlite3
import time
import uuid
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

from cryptography.fernet import Fernet
from itsdangerous import URLSafeTimedSerializer
from msal_extensions import build_encrypted_persistence
from msal_extensions.persistence import PersistenceNotFound

from .rules import evaluate


def uid():
    return uuid.uuid4().hex


class Database:
    def __init__(self, root, key=None):
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)
        if key is None:
            vault = build_encrypted_persistence(str(self.root / "vault"))
            try:
                key = vault.load().encode()
            except PersistenceNotFound:
                key = Fernet.generate_key()
                vault.save(key.decode())
        self.cipher = Fernet(key)
        self.launch_tickets = URLSafeTimedSerializer(
            hmac.digest(key, b"Bareed local browser access", "sha256")
        )
        self.path = self.root / "bareed.sqlite3"
        with self.connect() as db:
            db.executescript("""
                PRAGMA journal_mode=WAL;
                CREATE TABLE IF NOT EXISTS accounts (
                    id TEXT PRIMARY KEY, data BLOB, folders BLOB, status BLOB, paused INTEGER DEFAULT 0);
                CREATE TABLE IF NOT EXISTS messages (
                    id TEXT PRIMARY KEY, account TEXT, remote TEXT, folder TEXT, data BLOB,
                    summary BLOB, received REAL, flagstamp TEXT, thread TEXT,
                    UNIQUE(account,remote));
                CREATE INDEX IF NOT EXISTS messages_folder ON messages(account,folder);
                CREATE TABLE IF NOT EXISTS rules (
                    account TEXT, id TEXT PRIMARY KEY, position INTEGER, data BLOB);
                CREATE TABLE IF NOT EXISTS queue (
                    id INTEGER PRIMARY KEY, account TEXT, message TEXT, action BLOB,
                    state TEXT DEFAULT 'pending', error BLOB, attempts INTEGER DEFAULT 0, due REAL DEFAULT 0);
                CREATE INDEX IF NOT EXISTS queue_account ON queue(account,id);
                CREATE TABLE IF NOT EXISTS history (
                    id INTEGER PRIMARY KEY, account TEXT, stamp REAL, data BLOB);
                CREATE TABLE IF NOT EXISTS cursors (
                    account TEXT, folder TEXT, data BLOB, PRIMARY KEY(account,folder));
                CREATE TABLE IF NOT EXISTS items (
                    account TEXT, kind TEXT, id TEXT, data BLOB, PRIMARY KEY(account,kind,id));
                CREATE TABLE IF NOT EXISTS scheduled (
                    account TEXT, draft TEXT, due REAL NOT NULL, PRIMARY KEY(account,draft));
                CREATE INDEX IF NOT EXISTS scheduled_due ON scheduled(due);
                CREATE TABLE IF NOT EXISTS bridge_labels(
                    account TEXT, label TEXT, validity INTEGER, uid INTEGER, bridgekey TEXT,
                    PRIMARY KEY(account,label,uid));
            """)
            columns = {r[1] for r in db.execute("PRAGMA table_info(messages)")}
            for name, kind in (
                ("summary", "BLOB"),
                ("received", "REAL"),
                ("flagstamp", "TEXT"),
                ("thread", "TEXT"),
                ("bridgekey", "TEXT"),
            ):
                if name not in columns:
                    db.execute(f"ALTER TABLE messages ADD COLUMN {name} {kind}")
            db.execute(
                "CREATE INDEX IF NOT EXISTS messages_recency ON messages(account,folder,received DESC,id)"
            )
            db.execute("CREATE INDEX IF NOT EXISTS messages_thread ON messages(account,thread,received)")
            db.execute("CREATE INDEX IF NOT EXISTS messages_bridge ON messages(account,bridgekey)")
            for row in db.execute(
                "SELECT id,data FROM messages WHERE summary IS NULL OR thread IS NULL"
            ).fetchall():
                brief, stamp, thread = self.overview(self.unpack(row["data"]))
                db.execute(
                    "UPDATE messages SET summary=?,received=?,thread=? WHERE id=?",
                    (brief, stamp, thread, row["id"]),
                )

    @contextmanager
    def connect(self, write=False):
        db = sqlite3.connect(self.path, timeout=30)
        db.row_factory = sqlite3.Row
        try:
            with db:
                if write:
                    db.execute("BEGIN IMMEDIATE")
                yield db
        finally:
            db.close()

    def pack(self, data):
        return self.cipher.encrypt(json.dumps(data, ensure_ascii=False).encode())

    def unpack(self, data):
        return json.loads(self.cipher.decrypt(data)) if data else None

    def account(self, aid):
        with self.connect() as db:
            r = db.execute("SELECT * FROM accounts WHERE id=?", (aid,)).fetchone()
        if not r:
            raise KeyError("Account not found.")
        return dict(
            self.unpack(r["data"]),
            id=aid,
            folders=self.unpack(r["folders"]) or [],
            status=self.unpack(r["status"]) or "Ready",
            paused=bool(r["paused"]),
        )

    def add_account(self, config, folders=()):
        aid = config.get("id") or uid()
        with self.connect(True) as db:
            db.execute(
                "INSERT INTO accounts(id,data,folders) VALUES(?,?,?)",
                (aid, self.pack(config), self.pack(folders)),
            )
        return aid

    def rules(self, aid, db=None):
        if db is None:
            with self.connect() as conn:
                return self.rules(aid, conn)
        return [
            dict(self.unpack(r["data"]), id=r["id"])
            for r in db.execute("SELECT id,data FROM rules WHERE account=? ORDER BY position,id", (aid,))
        ]

    def message(self, db, aid, mid):
        row = db.execute("SELECT * FROM messages WHERE account=? AND id=?", (aid, mid)).fetchone()
        if not row:
            raise KeyError("Message not found.")
        return dict(self.unpack(row["data"]), id=mid, folder=row["folder"])

    def history(self, db, aid, data):
        db.execute(
            "INSERT INTO history(account,stamp,data) VALUES(?,?,?)", (aid, time.time(), self.pack(data))
        )
        db.execute(
            """DELETE FROM history WHERE account=? AND id <
                      (SELECT id FROM history WHERE account=? ORDER BY id DESC LIMIT 1 OFFSET 499)""",
            (aid, aid),
        )

    def apply(self, db, aid, message, action, enqueue=True):
        kind, value = action["type"], action.get("value")
        if kind == "move":
            changed = message["folder"] != value
            message["folder"] = value
        elif kind == "categorize":
            categories = message.setdefault("categories", [])
            changed = value not in categories
            if changed:
                categories.append(value)
        else:
            field = "flagged" if kind in {"flag", "unflag"} else "isRead"
            desired = kind in {"flag", "mark read"}
            changed = bool(message.get(field)) != desired
            message[field] = desired
        if changed and enqueue and aid != "sample":
            db.execute(
                "INSERT INTO queue(account,message,action) VALUES(?,?,?)",
                (aid, message["id"], self.pack(action)),
            )
        return changed

    def overview(self, message):
        brief = {
            k: message.get(k)
            for k in ("id", "subject", "from", "isRead", "flagged", "receivedDateTime", "categories")
        }
        stamp = (
            datetime.fromisoformat(brief["receivedDateTime"]).timestamp() if brief["receivedDateTime"] else 0
        )
        references = (message.get("references") or message.get("inReplyTo") or "").split()
        thread = (
            message.get("conversationId")
            or (references[0] if references else None)
            or message.get("internetMessageId")
            or message["id"]
        )
        return self.pack(brief), stamp, hashlib.sha256(thread.encode()).hexdigest()

    def save_message(self, db, aid, remote, message):
        brief, stamp, thread = self.overview(message)
        db.execute(
            """INSERT INTO messages(id,account,remote,folder,data,summary,received,thread) VALUES(?,?,?,?,?,?,?,?)
                      ON CONFLICT(id) DO UPDATE SET remote=excluded.remote,folder=excluded.folder,data=excluded.data,
                      summary=excluded.summary,received=excluded.received,thread=excluded.thread""",
            (message["id"], aid, remote, message["folder"], self.pack(message), brief, stamp, thread),
        )

    def run_rules(self, db, aid, message):
        result = evaluate(self.rules(aid, db), message)
        for action in result["actions"]:
            self.apply(db, aid, message, action)
        if result["trace"]:
            self.history(db, aid, {"subject": message.get("subject"), **result})
        return result

    def ingest(self, db, aid, remote, message, incoming):
        row = db.execute(
            "SELECT id,data FROM messages WHERE account=? AND remote=?", (aid, remote)
        ).fetchone()
        previous = self.unpack(row["data"]) if row else {}
        if "body" in message and message["body"] != previous.get("body"):
            previous.pop("html", None)
        message = {**previous, **message}
        message["id"] = row["id"] if row else uid()
        if row:
            pending = db.execute(
                "SELECT action FROM queue WHERE account=? AND message=? ORDER BY id", (aid, message["id"])
            )
            for p in pending:
                self.apply(db, aid, message, self.unpack(p[0]), enqueue=False)
        elif incoming:
            self.run_rules(db, aid, message)
        self.save_message(db, aid, remote, message)
        return message["id"]
