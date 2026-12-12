"""Stateless provider I/O for the native client. Mailbox storage belongs to Rust."""

import json
import os
import sys
import threading
import uuid
from pathlib import Path
from types import SimpleNamespace
from urllib.parse import quote

import requests

from bareed.graph import SCOPES, GraphMail, public_client
from bareed.imap_mail import (
    DeliveryUncertain,
    ImapMail,
    bridge_key,
    message_flags,
    read_mime,
    remote_key,
)


def emit(value):
    sys.stdout.buffer.write(json.dumps(value).encode() + b"\n")
    sys.stdout.buffer.flush()


def receive():
    return json.loads(sys.stdin.buffer.readline())


def sync_imap(adapter, client, folders, cursors):
    labels = {}
    for folder in folders:
        if folder["role"] == "label":
            validity = client.select_folder(folder["id"], readonly=True)[b"UIDVALIDITY"]
            ids = client.search(["ALL"])
            previous = cursors.get(folder["id"], {})
            cached = previous.get("keys", {}) if previous.get("validity") == validity else {}
            keys = {str(uid): cached[str(uid)] for uid in ids if str(uid) in cached}
            missing = [uid for uid in ids if str(uid) not in keys]
            for pos in range(0, len(missing), 16):
                for uid, row in client.fetch(missing[pos : pos + 16], ["BODY.PEEK[]"]).items():
                    keys[str(uid)] = bridge_key(row[b"BODY[]"])
            for digest in keys.values():
                labels.setdefault(digest, []).append(folder["id"])
            if keys != cached or previous.get("validity") != validity:
                emit({"cursor": folder["id"], "value": {"validity": validity, "keys": keys}})
    if adapter.a["provider"] == "proton":
        # Send only label metadata; already cached messages keep their downloaded body.
        emit({"labels": labels})
    for folder in folders:
        if folder["role"] == "label":
            continue
        fid = folder["id"]
        validity = client.select_folder(fid, readonly=True)[b"UIDVALIDITY"]
        ids = client.search(["ALL"])
        emit({"begin": fid})
        for pos in range(0, len(ids), 64):
            chunk = ids[pos : pos + 64]
            flags = client.fetch(chunk, ["FLAGS"])
            heads = []
            for uid, row in flags.items():
                head = dict(message_flags(row[b"FLAGS"]), remote=remote_key(fid, validity, uid), folder=fid)
                if adapter.a["provider"] == "proton":
                    head.pop("categories")
                heads.append(head)
            emit({"heads": heads})
            needed = receive()
            if not needed:
                continue
            uids = [json.loads(remote)[2] for remote in needed]
            for uid, row in client.fetch(uids, ["BODY.PEEK[]", "FLAGS", "INTERNALDATE"]).items():
                raw = row[b"BODY[]"]
                msg = read_mime(raw, row[b"INTERNALDATE"])
                msg.update(message_flags(row[b"FLAGS"]), folder=fid, remote=remote_key(fid, validity, uid))
                if adapter.a["provider"] == "proton":
                    msg["bridgeKey"] = bridge_key(raw)
                    msg["categories"] = labels.get(msg["bridgeKey"], [])
                emit({"message": msg, "incoming": folder["role"] == "inbox"})
        emit({"end": fid})


def sync_graph(adapter, client, folders, cursors):
    for folder in folders:
        fid = folder["id"]
        entry = "/me/mailFolders/" + quote(fid, safe="") + "/messages/delta"
        fields = "id,subject,from,toRecipients,ccRecipients,replyTo,body,receivedDateTime,isRead,flag,categories,importance,hasAttachments,internetMessageId"
        path = cursors.get(fid) or entry
        full = path == entry
        emit({"begin": fid})
        while True:
            try:
                page = adapter.req(client, "GET", path, params={"$select": fields} if path == entry else None)
            except requests.HTTPError as error:
                if error.response.status_code != 410 or path == entry:
                    raise
                path = entry
                full = True
                emit({"begin": fid})
                continue
            for message in page["value"]:
                if "@removed" in message:
                    emit({"removed": message["id"], "folder": fid})
                else:
                    message.update(remote=message["id"], folder=fid)
                    if "flag" in message:
                        message["flagged"] = message["flag"].get("flagStatus") == "flagged"
                    emit({"message": message, "incoming": folder["role"] == "inbox"})
            path = page.get("@odata.nextLink")
            if not path:
                if full:
                    emit({"end": fid})
                emit({"cursor": fid, "value": page["@odata.deltaLink"]})
                break


def watch_parent():
    """Terminate stalled network calls when the desktop process closes its pipe."""
    import select

    poller = select.poll()
    poller.register(sys.stdin.fileno(), select.POLLHUP | select.POLLERR)
    if poller.poll():
        os._exit(0)


def main():
    if os.name == "posix":
        threading.Thread(target=watch_parent, daemon=True).start()
    data = receive()
    config, op = data["config"], data["op"]
    root = SimpleNamespace(root=Path(data["root"]))
    if config["provider"] in ("imap", "proton"):
        for protocol in ("imap", "smtp"):
            config[protocol + "Port"] = int(config[protocol + "Port"])
            if not 0 < config[protocol + "Port"] < 65536 or config[protocol + "Tls"] not in (
                "TLS",
                "STARTTLS",
            ):
                raise ValueError("Check the incoming and outgoing TLS settings and ports.")
    if op == "connect" and config["provider"] == "outlook":
        config["clientId"] = str(uuid.UUID(config["clientId"]))
        client = public_client(root, config["clientId"])
        token = client.acquire_token_interactive(SCOPES, prompt="select_account", timeout=180)
        if "access_token" not in token:
            raise ValueError("Microsoft sign-in did not complete.")
        claims = token["id_token_claims"]
        local_id = claims.get("oid") or claims.get("sub")
        user = next(a for a in client.get_accounts() if local_id and a.get("local_account_id") == local_id)
        config.update(email=user["username"], homeId=user["home_account_id"])
    adapter = GraphMail(root, config) if config["provider"] == "outlook" else ImapMail(config)
    if op == "send":
        adapter.send(data["body"])
        emit({"ok": True})
        return
    with adapter.session() as client:
        if op == "queue":
            emit({"ready": True})
            while job := receive():
                try:
                    remote = adapter.apply(client, job["remote"], job["action"], job["message"])
                    emit({"remote": remote})
                except Exception as error:  # noqa: BLE001 - preserve per-message ordering across failures.
                    emit({"error": str(error)[:300]})
            emit({"ok": True})
        elif op == "folder":
            name = data["name"]
            if config["provider"] == "outlook":
                adapter.req(client, "POST", "/me/mailFolders", json={"displayName": name})
            else:
                client.create_folder("Folders/" + name if config["provider"] == "proton" else name)
            emit({"folders": adapter.folders(client)})
        elif op == "list-organizer":
            kind = data["kind"]
            fields = {
                "calendar": "id,subject,start,end,location,recurrence,seriesMasterId",
                "people": "id,displayName,companyName,emailAddresses",
                "tasks": "id,title,status,dueDateTime",
            }
            path = "/me/calendar/events" if kind == "calendar" else adapter.item_path(client, kind)
            for item in adapter.pages(client, path, {"$select": fields[kind]}):
                emit({"item": item})
            emit({"ok": True})
        elif op == "organizer":
            kind = data["kind"]
            path = "/me/calendar/events" if kind == "calendar" else adapter.item_path(client, kind)
            iid = data.get("id")
            if iid:
                path += "/" + quote(iid, safe="")
            body = dict(data["body"])
            body.pop("id", None)
            if data["remove"]:
                adapter.req(client, "DELETE", path)
                emit({"ok": True})
            else:
                result = adapter.req(client, "PATCH" if iid else "POST", path, json=body)
                emit(dict(body, id=iid) if iid and not result else result)
        else:
            config["folders"] = adapter.folders(client)
            if op == "connect":
                emit({"account": config})
            elif op == "sync":
                emit({"folders": config["folders"]})
                (sync_graph if config["provider"] == "outlook" else sync_imap)(
                    adapter, client, config["folders"], data.get("cursors", {})
                )
                emit({"ok": True})


if __name__ == "__main__":
    try:
        main()
    except Exception as error:  # noqa: BLE001 - report provider errors across the process boundary.
        emit({"error": str(error)[:300], "uncertain": isinstance(error, DeliveryUncertain)})
