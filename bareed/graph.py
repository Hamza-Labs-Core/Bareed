from contextlib import contextmanager, suppress
from urllib.parse import quote

import msal
import requests
from msal_extensions import PersistedTokenCache, build_encrypted_persistence
from urllib3.exceptions import MaxRetryError, NewConnectionError, ProxyError

from .imap_mail import DeliveryUncertain, recipients

BASE = "https://graph.microsoft.com/v1.0"
SCOPES = [
    "User.Read",
    "Mail.ReadWrite",
    "Mail.Send",
    "Calendars.ReadWrite",
    "Contacts.ReadWrite",
    "Tasks.ReadWrite",
]
FIELDS = (
    "id,parentFolderId,subject,from,replyTo,conversationId,toRecipients,ccRecipients,body,receivedDateTime,"
    "isRead,flag,categories,hasAttachments,importance,internetMessageId,isDraft"
)


def public_client(store, client_id):
    cache = PersistedTokenCache(build_encrypted_persistence(str(store.root / ("msal-" + client_id))))
    return msal.PublicClientApplication(
        client_id, authority="https://login.microsoftonline.com/consumers", token_cache=cache, timeout=25
    )


class GraphMail:
    def __init__(self, store, account):
        self.store, self.a = store, account

    @contextmanager
    def session(self):
        app = public_client(self.store, self.a["clientId"])
        user = next((u for u in app.get_accounts() if u["home_account_id"] == self.a["homeId"]), None)
        token = app.acquire_token_silent(SCOPES, account=user) if user else None
        if not token or "access_token" not in token:
            raise ValueError("Microsoft sign-in expired. Reconnect this account.")
        client = requests.Session()
        try:
            client.headers.update(
                {
                    "Authorization": "Bearer " + token["access_token"],
                    "Prefer": 'IdType="ImmutableId", outlook.body-content-type="text"',
                }
            )
            yield client
        finally:
            with suppress(OSError):
                client.close()

    @staticmethod
    def req(client, method, path, *, sending=False, **kwargs):
        url = BASE + path if path.startswith("/") else path
        if not url.startswith(BASE + "/"):
            raise ValueError("Invalid Graph continuation URL.")
        r = client.request(method, url, timeout=30, allow_redirects=False, **kwargs)
        if not 200 <= r.status_code < 300:
            raise requests.HTTPError(f"Microsoft Graph returned HTTP {r.status_code}.", response=r)
        if sending:
            if r.status_code != 202:
                raise DeliveryUncertain(
                    "Microsoft returned an unexpected send status. Check Sent before resending."
                )
            return {}
        return r.json() if r.content else {}

    def pages(self, client, path, params=None):
        while path:
            page = self.req(client, "GET", path, params=params)
            yield from page.get("value", [])
            path, params = page.get("@odata.nextLink"), None

    def folders(self, client):
        roles = {}
        for name, role in [
            ("inbox", "inbox"),
            ("deleteditems", "trash"),
            ("sentitems", "sent"),
            ("archive", "archive"),
            ("drafts", "drafts"),
        ]:
            try:
                r = self.req(client, "GET", "/me/mailFolders/" + name, params={"$select": "id"})
            except requests.HTTPError as e:
                if e.response.status_code == 404 and role != "inbox":
                    continue
                raise
            roles[r["id"]] = role
        result = []

        def visit(path, prefix=""):
            for f in self.pages(client, path):
                name = prefix + f["displayName"]
                result.append({"id": f["id"], "name": name, "role": roles.get(f["id"], "")})
                if f.get("childFolderCount"):
                    visit("/me/mailFolders/" + quote(f["id"], safe="") + "/childFolders", name + " / ")

        visit("/me/mailFolders")
        return result

    def pull(self, store, aid, client, folder):
        fid = folder["id"]
        entry = "/me/mailFolders/" + quote(fid, safe="") + "/messages/delta"
        with store.connect() as db:
            r = db.execute("SELECT data FROM cursors WHERE account=? AND folder=?", (aid, fid)).fetchone()
            url = store.unpack(r[0]) if r else entry
        unseen = None
        while True:
            if url == entry:
                with store.connect() as db:
                    unseen = {
                        row[0]
                        for row in db.execute(
                            "SELECT remote FROM messages WHERE account=? AND folder=?", (aid, fid)
                        )
                    }
            try:
                page = self.req(client, "GET", url, params={"$select": FIELDS} if url == entry else None)
            except requests.HTTPError as e:
                if e.response.status_code != 410 or url == entry:
                    raise
                with store.connect(True) as db:
                    db.execute("DELETE FROM cursors WHERE account=? AND folder=?", (aid, fid))
                url = entry
                continue
            cursor = page.get("@odata.nextLink") or page["@odata.deltaLink"]
            with store.connect(True) as db:
                for m in page["value"]:
                    remote = m["id"]
                    if unseen is not None:
                        unseen.discard(remote)
                    if "@removed" in m:
                        db.execute(
                            """DELETE FROM messages WHERE account=? AND remote=? AND folder=?
                                      AND NOT EXISTS(SELECT 1 FROM queue WHERE message=messages.id)""",
                            (aid, remote, fid),
                        )
                        continue
                    m["folder"] = m.get("parentFolderId", fid)
                    if "flag" in m:
                        m["flagged"] = m["flag"]["flagStatus"] == "flagged"
                    store.ingest(db, aid, remote, m, folder["role"] == "inbox")
                if unseen is None or "@odata.nextLink" not in page:
                    if unseen:
                        db.executemany(
                            """DELETE FROM messages WHERE account=? AND folder=? AND remote=?
                                          AND NOT EXISTS(SELECT 1 FROM queue WHERE message=messages.id)""",
                            [(aid, fid, remote) for remote in unseen],
                        )
                    db.execute("INSERT OR REPLACE INTO cursors VALUES(?,?,?)", (aid, fid, store.pack(cursor)))
            if "@odata.nextLink" not in page:
                break
            url = cursor

    def server_message(self, client, remote):
        try:
            m = self.req(client, "GET", "/me/messages/" + quote(remote, safe=""), params={"$select": FIELDS})
        except requests.HTTPError as e:
            if e.response.status_code == 404:
                return None
            raise
        m.update(folder=m["parentFolderId"], flagged=m.get("flag", {}).get("flagStatus") == "flagged")
        return m

    def apply(self, client, remote, action, message):
        path = "/me/messages/" + quote(remote, safe="")
        kind = action["type"]
        if kind == "move":
            current = self.req(client, "GET", path, params={"$select": "parentFolderId"})
            if current["parentFolderId"] != action["value"]:
                moved = self.req(client, "POST", path + "/move", json={"destinationId": action["value"]})
                return moved["id"]
        else:
            if kind == "categorize":
                current = self.req(client, "GET", path, params={"$select": "categories"})
                patch = {"categories": list(dict.fromkeys(current["categories"] + [action["value"]]))}
            elif kind in {"flag", "unflag"}:
                patch = {"flag": {"flagStatus": "flagged" if kind == "flag" else "notFlagged"}}
            else:
                patch = {"isRead": kind == "mark read"}
            self.req(client, "PATCH", path, json=patch)
        return remote

    def cleanup_reply(self, client, reply_id):
        # Scope deletion to Drafts, even if an immutable ID now refers to a sent message.
        path = "/me/mailFolders/drafts/messages/" + quote(reply_id, safe="")
        try:
            self.req(client, "DELETE", path)
        except requests.HTTPError as error:
            if error.response.status_code != 404:
                return
        except requests.RequestException:
            return
        if "id" in self.a:
            with self.store.connect(True) as db:
                db.execute(
                    "DELETE FROM items WHERE account=? AND kind='failedReply' AND id=?",
                    (self.a["id"], reply_id),
                )

    def cleanup_failed_replies(self, client):
        with self.store.connect() as db:
            replies = db.execute(
                "SELECT id FROM items WHERE account=? AND kind='failedReply'", (self.a["id"],)
            ).fetchall()
        for row in replies:
            self.cleanup_reply(client, row["id"])

    def submit(self, client, path, body):
        try:
            self.req(client, "POST", path, json=body, sending=True)
        except requests.ConnectTimeout:
            raise
        except requests.HTTPError as error:
            if error.response.status_code < 500:
                raise
            raise DeliveryUncertain(
                "Microsoft returned a server error. Check Sent before resending."
            ) from error
        except requests.RequestException as error:
            reason = error.args[0] if error.args else None
            if isinstance(reason, MaxRetryError):
                reason = reason.reason
            if isinstance(reason, ProxyError):
                reason = reason.original_error
            if isinstance(reason, NewConnectionError):
                raise  # DNS lookup or socket connection failed before the POST could be written.
            raise DeliveryUncertain("Delivery is uncertain. Check Sent before resending.") from error

    def send(self, draft):
        msg = {"subject": draft["subject"], "body": {"contentType": "Text", "content": draft["body"]}}
        if draft.get("html"):
            msg["body"] = {"contentType": "HTML", "content": draft["html"]}
        for field in ("to", "cc", "bcc"):
            msg[field + "Recipients"] = recipients([draft.get(field, "")])
        msg["attachments"] = [
            {
                "@odata.type": "#microsoft.graph.fileAttachment",
                "name": a["name"],
                "contentType": a.get("contentType", "application/octet-stream"),
                "contentBytes": a["contentBytes"],
            }
            for a in draft.get("attachments", [])
        ]
        with self.session() as client:
            path = "/me/sendMail"
            body = {"message": msg}
            deferred = draft.get("deferUntil")
            extended = [{"id": "SystemTime 0x3FEF", "value": deferred}] if deferred else []
            created_reply = None
            if draft.get("replyRemote"):
                source = "/me/messages/" + quote(draft["replyRemote"], safe="")
                method = draft["replyMethod"]
                if deferred:
                    create = {"reply": "createReply", "replyAll": "createReplyAll"}[method]
                    reply = self.req(client, "POST", source + "/" + create, json=body)
                    created_reply = reply["id"]
                    remote = "/me/messages/" + quote(created_reply, safe="")
                    path, body = remote + "/send", None
                else:
                    path = source + "/" + method
            elif deferred:
                msg["singleValueExtendedProperties"] = extended
            try:
                if created_reply:
                    self.req(client, "PATCH", remote, json={"singleValueExtendedProperties": extended})
                self.submit(client, path, body)
            except requests.RequestException:
                if created_reply:
                    if "id" in self.a:
                        with self.store.connect(True) as db:
                            db.execute(
                                "INSERT OR IGNORE INTO items VALUES(?,'failedReply',?,NULL)",
                                (self.a["id"], created_reply),
                            )
                    self.cleanup_reply(client, created_reply)
                raise

    def item_path(self, client, kind):
        if kind == "tasks":
            lists = self.pages(client, "/me/todo/lists")
            default = next((l for l in lists if l.get("wellknownListName") == "defaultList"), None)
            if not default:
                raise ValueError("Microsoft To Do has no default list.")
            return "/me/todo/lists/" + quote(default["id"], safe="") + "/tasks"
        return {"people": "/me/contacts", "calendar": "/me/events"}[kind]
