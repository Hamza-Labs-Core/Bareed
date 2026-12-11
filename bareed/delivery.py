import base64
import time
from datetime import UTC, datetime
from smtplib import SMTPRecipientsRefused, SMTPResponseException

from .imap_mail import DeliveryUncertain, recipients
from .rules import clean_text
from .storage import uid


def future_time(value):
    when = datetime.fromisoformat(clean_text(value, 100))
    if when.tzinfo is None or when <= datetime.now(UTC):
        raise ValueError("Select a future time with a time zone.")
    return when.astimezone(UTC)


def send_draft(store, aid, iid, transport, *, when=None, local=False, due=False):
    a = store.account(aid)
    with store.connect(True) as db:
        row = db.execute(
            """SELECT i.data,a.paused FROM items i JOIN accounts a ON i.account=a.id
               WHERE i.account=? AND i.kind='drafts' AND i.id=?""",
            (aid, iid),
        ).fetchone()
        if not row:
            raise KeyError("Draft not found.")
        if row["paused"] and aid != "sample" and not local:
            raise ValueError("Draft saved. Reconnect to send.")
        draft = store.unpack(row["data"])
        if due:
            row = db.execute(
                "SELECT due FROM scheduled WHERE account=? AND draft=? AND due<=?", (aid, iid, time.time())
            ).fetchone()
            if not row or draft.get("delivery"):
                return
        elif draft.get("scheduledAt"):
            raise ValueError("Cancel the existing schedule before changing this draft.")
        if draft.get("delivery"):
            raise ValueError("Delivery is uncertain. Check Sent before composing another copy.")
        if not recipients([draft["to"]]):
            raise ValueError("Enter a recipient.")
        for field in ("to", "cc", "bcc", "subject"):
            if any(c in draft[field] for c in "\r\n"):
                raise ValueError("Unexpected newline in a mail header.")
        for file in draft["attachments"]:
            clean_text(file["name"], 512)
            base64.b64decode(file["contentBytes"], validate=True)
        if draft.get("replySource") and not due:
            if draft.get("replyMethod") not in {"reply", "replyAll"}:
                raise ValueError("Invalid reply type.")
            source = store.message(db, aid, draft["replySource"])
            draft["replyRemote"] = db.execute(
                "SELECT remote FROM messages WHERE id=? AND account=?", (draft["replySource"], aid)
            ).fetchone()[0]
            draft["inReplyTo"] = " ".join((source.get("internetMessageId") or "").split())
            draft["references"] = " ".join((source.get("references", "") + " " + draft["inReplyTo"]).split())
        if local:
            draft.pop("scheduleError", None)
            draft.pop("scheduleAttempts", None)
            draft["scheduledAt"] = when.isoformat()
            db.execute("INSERT INTO scheduled(account,draft,due) VALUES(?,?,?)", (aid, iid, when.timestamp()))
            db.execute(
                "UPDATE items SET data=? WHERE account=? AND kind='drafts' AND id=?",
                (store.pack(draft), aid, iid),
            )
            return
        if when:
            draft["deferUntil"] = when.isoformat()
        draft["delivery"] = "Check Sent before resending"
        claim = store.pack(draft)
        db.execute("DELETE FROM scheduled WHERE account=? AND draft=?", (aid, iid))
        db.execute(
            "UPDATE items SET data=? WHERE account=? AND kind='drafts' AND id=?",
            (claim, aid, iid),
        )
    if aid != "sample":
        try:
            transport(store, a).send(draft)
        except DeliveryUncertain:
            raise
        except Exception as e:
            draft.pop("delivery")
            draft.pop("deferUntil", None)
            if due:
                draft["scheduleError"] = "Scheduled send failed: " + str(e)[:180]
            response = getattr(e, "response", None)
            transient = isinstance(e, OSError)
            if isinstance(e, SMTPResponseException):
                transient = 400 <= e.smtp_code < 500
            if isinstance(e, SMTPRecipientsRefused):
                transient = any(400 <= code < 500 for code, _ in e.recipients.values())
            if response is not None:
                transient = response.status_code in (408, 429) or response.status_code >= 500
            with store.connect(True) as db:
                if due and transient:
                    attempt = min(draft.get("scheduleAttempts", 0) + 1, 7)
                    draft["scheduleAttempts"] = attempt
                    delay = min(3600, 60 * 2 ** (attempt - 1))
                    if response is not None:
                        retry_after = response.headers.get("Retry-After", "")
                        if retry_after.isascii() and retry_after.isdigit() and len(retry_after) <= 10:
                            delay = max(delay, int(retry_after))
                else:
                    draft.pop("scheduledAt", None)
                restored = db.execute(
                    "UPDATE items SET data=? WHERE account=? AND kind='drafts' AND id=? AND data=?",
                    (store.pack(draft), aid, iid, claim),
                ).rowcount
                if restored and due and transient:
                    db.execute(
                        "INSERT INTO scheduled(account,draft,due) VALUES(?,?,?)",
                        (aid, iid, time.time() + delay),
                    )
            raise
    with store.connect(True) as db:
        if aid == "sample":
            m = {
                "id": uid(),
                "folder": "Sent",
                "subject": draft["subject"],
                "from": {"emailAddress": {"name": "Jenny", "address": "jenny@example.com"}},
                "toRecipients": recipients([draft["to"]]),
                "ccRecipients": recipients([draft["cc"]]),
                "isRead": True,
                "flagged": False,
                "body": {"content": draft["body"]},
                "references": draft.get("references", ""),
                "internetMessageId": "<" + iid + "@example.test>",
                "html": draft.get("html", ""),
                "attachments": draft["attachments"],
                "hasAttachments": bool(draft["attachments"]),
                "receivedDateTime": datetime.now(UTC).isoformat(),
            }
            store.save_message(db, aid, m["id"], m)
        db.execute(
            "DELETE FROM items WHERE account=? AND kind='drafts' AND id=? AND data=?", (aid, iid, claim)
        )
