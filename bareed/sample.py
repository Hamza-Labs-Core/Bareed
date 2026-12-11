import json
from datetime import UTC, datetime, timedelta
from pathlib import Path

from .storage import uid


def seed(store):
    with store.connect() as db:
        if db.execute("SELECT 1 FROM accounts WHERE id='sample'").fetchone():
            return
    folders = [
        {"id": name, "name": name, "role": name.lower()}
        for name in ["Inbox", "Archive", "Sent", "Trash", "Reservations"]
    ]
    store.add_account({"id": "sample", "provider": "sample", "email": "Sample mailbox"}, folders)
    now = datetime.now(UTC)
    with store.connect(True) as db:
        for m in json.loads(Path(__file__).with_name("sample.json").read_text(encoding="utf8")):
            address = m["sender"].lower().replace(" ", ".") + "@example.com"
            text = "\n\n".join(m["body"] + m.get("steps", []) + m.get("closing", []))
            message = {
                "id": str(m["id"]),
                "folder": "Inbox",
                "subject": m["subject"],
                "internetMessageId": "<sample-" + str(m["id"]) + "@example.test>",
                "from": {"emailAddress": {"name": m["sender"], "address": address}},
                "toRecipients": [{"emailAddress": {"address": "jenny@example.com"}}],
                "ccRecipients": [],
                "body": {"contentType": "text", "content": text},
                "isRead": not m["unread"],
                "flagged": m["liked"],
                "categories": [],
                "importance": "normal",
                "receivedDateTime": (now - timedelta(minutes=55 + 15 * m["id"])).isoformat(),
                "sampleBody": m,
            }
            store.save_message(db, "sample", message["id"], message)
        for i, (name, pattern, action) in enumerate(
            [
                ("File reservations", "*reservation*", {"type": "move", "value": "Reservations"}),
                ("Read automation updates", "*Automations*", {"type": "mark read"}),
            ]
        ):
            rule = {
                "name": name,
                "enabled": True,
                "stop": False,
                "mode": "all",
                "exceptions": [],
                "conditions": [{"field": "subject", "op": "wildcard", "value": pattern}],
                "actions": [action],
            }
            db.execute("INSERT INTO rules VALUES(?,?,?,?)", ("sample", uid(), i, store.pack(rule)))
        items = {
            "tasks": [
                {"title": "Confirm lunch with Nina", "status": "notStarted"},
                {"title": "Review Automations 2.0 workflow", "status": "notStarted"},
            ],
            "people": [
                {
                    "displayName": n,
                    "emailAddresses": [{"address": n.lower().replace(" ", ".") + "@example.com"}],
                }
                for n in ("Stephanie Cook", "Nina Novak", "Chris Jackson")
            ],
            "calendar": [
                {
                    "subject": n,
                    "start": {"dateTime": now.replace(hour=h, minute=0).isoformat()},
                    "end": {"dateTime": now.replace(hour=h, minute=30).isoformat()},
                }
                for n, h in [("Family dinner planning", 10), ("Lunch tomorrow?", 13), ("Project sync", 16)]
            ],
        }
        for kind, rows in items.items():
            for item in rows:
                db.execute("INSERT INTO items VALUES(?,?,?,?)", ("sample", kind, uid(), store.pack(item)))
