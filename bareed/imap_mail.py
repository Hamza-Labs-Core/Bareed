import base64
import hashlib
import json
import re
import smtplib
import ssl
import time
from contextlib import contextmanager, suppress
from datetime import UTC, datetime
from email import policy
from email.message import EmailMessage
from email.parser import BytesHeaderParser, BytesParser
from email.utils import formatdate, getaddresses, make_msgid
from html.parser import HTMLParser
from math import ceil

from imapclient import IMAPClient

from .formatting import safe_html


class ReviewNeeded(Exception):
    """Remote state needs user review before this operation can proceed."""


class DeliveryUncertain(Exception):
    """Submission may have reached the provider."""


class PlainText(HTMLParser):
    def __init__(self):
        super().__init__()
        self.parts = []
        self.hidden = 0

    def handle_starttag(self, tag, attrs):
        if tag in {"script", "style"}:
            self.hidden += 1
        if tag in {"br", "p", "div", "li", "tr"}:
            self.parts.append("\n")

    def handle_endtag(self, tag):
        if tag in {"script", "style"}:
            self.hidden = max(0, self.hidden - 1)

    def handle_data(self, data):
        if not self.hidden:
            self.parts.append(data)


def recipients(headers):
    return [{"emailAddress": {"name": n, "address": a}} for n, a in getaddresses(headers) if a]


def scheduled_mail_options(smtp, deferred):
    if not deferred:
        return []
    if not smtp.has_extn("FUTURERELEASE"):
        raise ValueError("This SMTP server does not offer scheduled delivery. Choose local scheduling.")
    limits = smtp.esmtp_features["futurerelease"].split()
    if len(limits) != 2 or not re.fullmatch(r"[1-9][0-9]{0,8}", limits[0]):
        raise ValueError("The SMTP server advertised invalid scheduling limits.")
    try:
        latest = datetime.fromisoformat(limits[1])
    except ValueError as error:
        raise ValueError("The SMTP server advertised an invalid scheduling deadline.") from error
    if latest.utcoffset() is None:
        raise ValueError("The SMTP server advertised a scheduling deadline without a time zone.")
    target = datetime.fromisoformat(deferred)
    if target.utcoffset() is None:
        raise ValueError("Select a future time with a time zone.")
    delay = ceil(target.timestamp() - time.time())
    if not 0 < delay <= int(limits[0]) or target > latest:
        raise ValueError("Choose a future time within the SMTP server’s scheduling interval.")
    return ["HOLDFOR=" + str(delay)]


def text_content(part):
    if part is None:
        return ""
    try:
        return part.get_content()
    except (LookupError, UnicodeError, ValueError):
        return (part.get_payload(decode=True) or b"").decode("utf-8", errors="replace")


def read_mime(raw, stamp):
    msg = BytesParser(policy=policy.default).parsebytes(raw)
    part = msg.get_body(preferencelist=("plain", "html"))
    body = text_content(part)
    if part and part.get_content_type() == "text/html":
        parser = PlainText()
        parser.feed(body)
        body = "".join(parser.parts)
    attachments = []
    for p in msg.iter_attachments():
        data = p.get_payload(decode=True)
        if data is None and p.is_multipart():
            data = p.as_bytes()
        attachments.append(
            {
                "name": p.get_filename() or "attachment",
                "contentType": p.get_content_type(),
                "contentBytes": base64.b64encode(data or b"").decode(),
            }
        )
    rich = msg.get_body(preferencelist=("html",))
    return {
        "html": safe_html(text_content(rich)) if rich else "",
        "subject": str(msg.get("Subject", "")),
        "internetMessageId": str(msg.get("Message-ID", "")),
        "replyTo": recipients(msg.get_all("Reply-To", [])),
        "references": str(msg.get("References", "")),
        "inReplyTo": str(msg.get("In-Reply-To", "")),
        "from": next(iter(recipients(msg.get_all("From", []))), {}),
        "toRecipients": recipients(msg.get_all("To", [])),
        "ccRecipients": recipients(msg.get_all("Cc", [])),
        "body": {"contentType": "text", "content": body},
        "receivedDateTime": stamp.astimezone(UTC).isoformat(),
        "hasAttachments": bool(attachments),
        "attachments": attachments,
        "importance": str(msg.get("Importance", "normal")).lower(),
    }


def remote_key(folder, validity, uid):
    return json.dumps([folder, int(validity), int(uid)], separators=(",", ":"))


def bridge_key(raw):
    headers = BytesHeaderParser(policy=policy.default).parsebytes(raw.split(b"\r\n\r\n", 1)[0])
    internal = headers.get("X-Pm-Internal-Id")
    identity = b"id:" + str(internal).strip().encode() if internal else b"mime:" + raw
    return hashlib.sha256(identity).hexdigest()


def message_flags(marks):
    flags = {mark.lower() for mark in marks}
    categories = []
    for mark in sorted(flags):
        if mark.startswith(b"bareed-"):
            encoded = mark[7:]
            try:
                categories.append(
                    base64.b32decode(encoded + b"=" * (-len(encoded) % 8), casefold=True).decode()
                )
            except (ValueError, UnicodeError):
                continue
    return {"isRead": b"\\seen" in flags, "flagged": b"\\flagged" in flags, "categories": categories}


def tls_context(account):
    if account["provider"] != "proton":
        return ssl.create_default_context()
    if any(account[k] not in {"localhost", "127.0.0.1", "::1"} for k in ("imapHost", "smtpHost")):
        raise ValueError("Proton Bridge must be on this computer.")
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_verify_locations(cadata=account["certificate"])
    # Pin the user-exported Bridge certificate. Local Bridge hostnames can differ from its SAN.
    ctx.check_hostname = False
    return ctx


class ImapMail:
    def __init__(self, account, access_token=None):
        self.a = account
        self.ctx = tls_context(account)
        self.access_token = access_token
        self.labels = {}
        self.label_uids = {}
        self.physical_keys = set()

    def load_labels(self, store, aid, client, folders):
        """Snapshot Bridge label membership before evaluating any incoming message."""
        labels = {}
        label_uids = {}
        with store.connect() as db:
            cached = {
                (r["label"], r["validity"], r["uid"]): r["bridgekey"]
                for r in db.execute("SELECT * FROM bridge_labels WHERE account=?", (aid,))
            }
        previous = set(cached)
        for folder in folders:
            if folder["role"] != "label":
                continue
            name = folder["id"]
            validity = client.select_folder(name, readonly=True)[b"UIDVALIDITY"]
            ids = sorted(client.search(["ALL"]))
            missing = [i for i in ids if (name, validity, i) not in cached]
            for pos in range(0, len(missing), 25):
                for i, row in client.fetch(missing[pos : pos + 25], ["BODY.PEEK[]"]).items():
                    cached[name, validity, i] = bridge_key(row[b"BODY[]"])
            for i in ids:
                key = cached.get((name, validity, i))
                if key:
                    labels.setdefault(key, set()).add(name)
                    label_uids[name, validity, i] = key
        removed = previous - label_uids.keys()
        added = label_uids.keys() - previous
        if added or removed:
            with store.connect(True) as db:
                db.executemany(
                    "DELETE FROM bridge_labels WHERE account=? AND label=? AND validity=? AND uid=?",
                    [(aid, *identity) for identity in removed],
                )
                db.executemany(
                    "INSERT INTO bridge_labels VALUES(?,?,?,?,?)",
                    [(aid, *identity, label_uids[identity]) for identity in added],
                )
        self.labels, self.label_uids = labels, label_uids
        self.physical_keys.clear()

    @contextmanager
    def session(self):
        a = self.a
        implicit = a["imapTls"] == "TLS"
        with IMAPClient(
            a["imapHost"], a["imapPort"], ssl=implicit, ssl_context=self.ctx, timeout=25
        ) as client:
            if not implicit:
                client.starttls(self.ctx)
            if self.access_token:
                client.oauth2_login(a["username"], self.access_token())
            else:
                client.login(a["username"], a["password"])
            yield client

    def folders(self, client):
        result = []
        for flags, delimiter, name in client.list_folders():
            tags = {f.decode().lower().lstrip("\\") for f in flags}
            if "noselect" in tags:
                continue
            role = next((r for r in ("trash", "archive", "sent", "drafts", "junk") if r in tags), "")
            if not role and name.lower() in {"inbox", "archive", "trash", "drafts", "sent", "spam"}:
                role = name.lower()
            sep = delimiter.decode() if isinstance(delimiter, bytes) else delimiter
            if self.a["provider"] == "proton" and sep and name.casefold().startswith("labels" + sep):
                role = "label"
            result.append({"id": name, "name": name, "role": role})
        return result

    def pull(self, store, aid, client, folder):
        name = folder["id"]
        info = client.select_folder(name, readonly=True)
        validity = info[b"UIDVALIDITY"]
        ids = sorted(client.search(["ALL"]))
        with store.connect() as db:
            known = {}
            for row in db.execute(
                "SELECT remote,id,flagstamp,bridgekey FROM messages WHERE account=? AND remote IS NOT NULL",
                (aid,),
            ):
                f, v, u = json.loads(row["remote"])
                if f == name:
                    known[(v, u)] = row
        proton = self.a["provider"] == "proton"
        if proton and folder["role"] == "label":
            # Keep a label-folder UID only for messages absent from every physical folder.
            ids = [i for i in ids if self.label_uids.get((name, validity, i)) not in self.physical_keys]
        for start in range(0, len(ids), 25):
            chunk = ids[start : start + 25]
            fresh = [
                i
                for i in chunk
                if (validity, i) not in known or (proton and not known[validity, i]["bridgekey"])
            ]
            old = [i for i in chunk if i not in fresh]
            data = client.fetch(fresh, ["BODY.PEEK[]", "INTERNALDATE", "FLAGS"]) if fresh else {}
            flags = client.fetch(old, ["FLAGS"]) if old else {}
            with store.connect(True) as db:
                for i, item in (data | flags).items():
                    marks = item[b"FLAGS"]
                    key = None
                    state = message_flags(marks)
                    if proton:
                        key = (
                            bridge_key(item[b"BODY[]"])
                            if b"BODY[]" in item
                            else known[validity, i]["bridgekey"]
                        )
                        self.physical_keys.add(key)
                        state["categories"] = sorted(self.labels.get(key, ()))
                    stamp = hashlib.sha256(json.dumps(state, sort_keys=True).encode()).hexdigest()
                    if (validity, i) in known and known[(validity, i)]["flagstamp"] == stamp:
                        continue
                    m = read_mime(item[b"BODY[]"], item[b"INTERNALDATE"]) if b"BODY[]" in item else {}
                    m.update(folder=name, **state)
                    mid = store.ingest(db, aid, remote_key(name, validity, i), m, folder["role"] == "inbox")
                    db.execute("UPDATE messages SET flagstamp=?,bridgekey=? WHERE id=?", (stamp, key, mid))
        current = set(ids)
        with store.connect(True) as db:
            for (v, i), row in known.items():
                if v != validity or i not in current:
                    db.execute(
                        """DELETE FROM messages WHERE id=? AND NOT EXISTS
                                  (SELECT 1 FROM queue WHERE message=?)""",
                        (row["id"], row["id"]),
                    )

    def apply(self, client, remote, action, message):
        folder, validity, uid = json.loads(remote)
        meta = client.select_folder(folder)
        if meta[b"UIDVALIDITY"] != validity or not client.fetch([uid], ["UID"]):
            raise ReviewNeeded("The source UID changed or disappeared. Check the server copy.")
        kind = action["type"]
        if kind == "categorize" and self.a["provider"] == "proton":
            # Copy into the virtual label mailbox while retaining the physical source.
            target = action["value"]
            if target not in {f["id"] for f in self.folders(client) if f["role"] == "label"}:
                raise ReviewNeeded("Choose a label exposed by Proton Mail Bridge.")
            client.copy([uid], target)
            return remote
        if kind == "move":
            target = action["value"]
            if not client.has_capability("MOVE") or not client.has_capability("UIDPLUS"):
                raise ReviewNeeded("This server lacks MOVE or UIDPLUS. Move the message in webmail.")
            reply = client.move([uid], target) or b""
            match = re.search(rb"COPYUID\s+(\d+)\s+\d+\s+(\d+)", reply, re.IGNORECASE)
            if not match:
                # Some servers return COPYUID as a separate untagged OK response.
                _, parts = client._imap.response("COPYUID")
                match = re.search(rb"(\d+)\s+\d+\s+(\d+)", b" ".join(p for p in parts if p))
            if not match:
                raise ReviewNeeded(
                    "Move was submitted without a destination UID. Check the destination folder."
                )
            return remote_key(target, match[1], match[2])
        if kind == "categorize":
            mark = "Bareed-" + base64.b32encode(action["value"].encode()).decode().rstrip("=")
            allowed = meta.get(b"PERMANENTFLAGS", ())
            if b"\\*" not in allowed and mark.encode().lower() not in {f.lower() for f in allowed}:
                raise ReviewNeeded("This server does not accept custom IMAP flags.")
        else:
            mark = "\\Seen" if kind in {"mark read", "mark unread"} else "\\Flagged"
        change = client.remove_flags if kind in {"mark unread", "unflag"} else client.add_flags
        acknowledged = change([uid], [mark])
        marks = acknowledged.get(uid)
        if marks is None:
            marks = client.fetch([uid], ["FLAGS"]).get(uid, {}).get(b"FLAGS")
        expected = kind not in {"mark unread", "unflag"}
        if marks is None or (mark.encode().lower() in {f.lower() for f in marks}) != expected:
            raise ReviewNeeded("The server did not retain the requested flag.")
        return remote

    def server_message(self, client, remote):
        folder, validity, uid = json.loads(remote)
        if folder not in {f["id"] for f in self.folders(client)}:
            return None
        if client.select_folder(folder, readonly=True)[b"UIDVALIDITY"] != validity:
            return None
        row = client.fetch([uid], ["BODY.PEEK[]", "INTERNALDATE", "FLAGS"]).get(uid)
        if not row:
            return None
        m = read_mime(row[b"BODY[]"], row[b"INTERNALDATE"])
        state = message_flags(row[b"FLAGS"])
        if self.a["provider"] == "proton":
            state["categories"] = sorted(self.labels.get(bridge_key(row[b"BODY[]"]), ()))
        m.update(folder=folder, **state)
        return m

    def send(self, draft):
        a = self.a
        msg = EmailMessage()
        msg["From"], msg["To"], msg["Subject"] = a["email"], draft["to"], draft["subject"]
        msg["Date"], msg["Message-ID"] = formatdate(localtime=True), make_msgid()
        if draft.get("inReplyTo"):
            msg["In-Reply-To"] = draft["inReplyTo"]
            msg["References"] = draft["references"]
        for field in ("cc", "bcc"):
            if draft.get(field):
                msg[field] = draft[field]
        msg.set_content(draft["body"])
        if draft.get("html"):
            msg.add_alternative(draft["html"], subtype="html")
        for attachment in draft.get("attachments", []):
            msg.add_attachment(
                base64.b64decode(attachment["contentBytes"]),
                maintype="application",
                subtype="octet-stream",
                filename=attachment["name"],
            )
        if a["smtpTls"] == "TLS":
            smtp = smtplib.SMTP_SSL(a["smtpHost"], a["smtpPort"], context=self.ctx, timeout=25)
        else:
            smtp = smtplib.SMTP(a["smtpHost"], a["smtpPort"], timeout=25)
        try:
            if a["smtpTls"] == "STARTTLS":
                smtp.starttls(context=self.ctx)
            if self.access_token:
                bearer = "user=" + a["username"] + "\x01auth=Bearer " + self.access_token() + "\x01\x01"
                smtp.ehlo()
                smtp.auth("XOAUTH2", lambda challenge=None: bearer if challenge is None else "")
            else:
                smtp.login(a["username"], a["password"])
            try:
                options = scheduled_mail_options(smtp, draft.get("deferUntil"))
                refused = smtp.send_message(msg, mail_options=options)
            except smtplib.SMTPNotSupportedError as error:
                # send_message checks SMTPUTF8 before it submits the envelope.
                raise ValueError(str(error)) from error
            except (smtplib.SMTPRecipientsRefused, smtplib.SMTPSenderRefused, smtplib.SMTPDataError):
                raise
            except (OSError, smtplib.SMTPException) as error:
                raise DeliveryUncertain("Delivery is uncertain. Check Sent before resending.") from error
            if refused:
                raise DeliveryUncertain("SMTP accepted only some recipients. Check Sent before resending.")
        finally:
            # A socket teardown error cannot undo the server's DATA reply.
            with suppress(OSError):
                smtp.close()
        if a.get("saveSent"):
            try:
                with self.session() as client:
                    sent = next((f["id"] for f in self.folders(client) if f["role"] == "sent"), None)
                    if not sent:
                        raise ValueError("No Sent folder is advertised.")
                    client.append(sent, msg.as_bytes(policy=policy.SMTP), flags=[b"\\Seen"])
            except Exception as e:
                raise DeliveryUncertain(
                    "SMTP accepted the message. Saving its Sent copy failed. Do not resend it."
                ) from e
