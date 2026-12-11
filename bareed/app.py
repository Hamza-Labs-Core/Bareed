import hmac
import os
import secrets
import time
import uuid
from pathlib import Path
from urllib.parse import quote

from flask import Flask, Response, abort, jsonify, redirect, request
from itsdangerous import BadSignature

from .formatting import safe_html
from .graph import SCOPES, GraphMail, public_client
from .imap_mail import ImapMail, tls_context
from .imap_oauth import begin as begin_imap_oauth
from .rules import ACTIONS, clean_text, evaluate, validate
from .sample import seed
from .storage import Database, uid
from .sync import Synchronizer, provider

ROOT = Path(__file__).resolve().parent.parent
REDIRECT = "http://localhost:8765/auth/callback"


def profile_root():
    return Path(os.getenv("LOCALAPPDATA", Path.home() / ".local/share")) / "Bareed"


def bridge_rows(where):
    # Aggregate views can expose one Bridge message through several IMAP mailboxes.
    return (
        """SELECT id,summary,folder,received,ROW_NUMBER() OVER (
                 PARTITION BY COALESCE(bridgekey,id)
                 ORDER BY CASE WHEN lower(folder)='inbox' THEN 0
                               WHEN lower(folder) LIKE 'labels/%' THEN 3
                               WHEN lower(folder) IN ('all mail','starred') THEN 2 ELSE 1 END, id
              ) AS copy_number FROM messages WHERE """
        + where
    )


def create_app(root=None, key=None):
    app = Flask(__name__, static_folder=str(ROOT / "static"))
    app.config.update(MAX_CONTENT_LENGTH=6 * 1024 * 1024, TRUSTED_HOSTS=["localhost", "127.0.0.1", "[::1]"])
    store = Database(root or profile_root(), key)
    seed(store)
    sync = Synchronizer(store)
    app.extensions.update(store=store, sync=sync)
    token = secrets.token_urlsafe(32)
    browser_session = secrets.token_urlsafe(32)
    consumed = {}
    flows = {}
    imap_flows = {}

    @app.before_request
    def protect():
        if request.path != "/unlock" and not hmac.compare_digest(
            request.cookies.get("bareed_session", ""), browser_session
        ):
            if request.path == "/":
                return Response(
                    "Open Bareed using its local launcher to unlock this browser.",
                    status=401,
                    mimetype="text/plain",
                )
            abort(401)
        if request.method not in ("GET", "HEAD", "OPTIONS"):
            if not hmac.compare_digest(request.headers.get("X-Bareed", ""), token):
                abort(403)
            if not request.is_json:
                abort(415)

    @app.after_request
    def headers(r):
        r.headers.update(
            {
                "Cache-Control": "no-store",
                "X-Content-Type-Options": "nosniff",
                "Referrer-Policy": "no-referrer",
                "X-Frame-Options": "DENY",
                "Content-Security-Policy": "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; form-action 'self'",
            }
        )
        return r

    @app.errorhandler(KeyError)
    def missing(e):
        return jsonify(error=str(e)), 404

    @app.errorhandler(ValueError)
    def invalid(e):
        return jsonify(error=str(e)), 400

    @app.errorhandler(Exception)
    def error(e):
        from werkzeug.exceptions import HTTPException

        if isinstance(e, HTTPException):
            return jsonify(error=e.description), e.code
        return jsonify(error=str(e)[:350] or "The provider could not complete the request."), 502

    @app.get("/")
    def index():
        page = (ROOT / "static/inbox.html").read_text(encoding="utf8")
        return page.replace("</head>", f'<meta name="bareed-token" content="{token}"></head>')

    @app.get("/unlock")
    def unlock():
        try:
            nonce = store.launch_tickets.loads(request.args.get("ticket", ""), max_age=90)
        except BadSignature:
            abort(403)
        now = time.monotonic()
        for item in [k for k, deadline in consumed.items() if deadline < now]:
            consumed.pop(item, None)
        if nonce in consumed:
            abort(403)
        consumed[nonce] = now + 100
        response = redirect("/")
        response.set_cookie("bareed_session", browser_session, httponly=True, samesite="Lax", path="/")
        return response

    def payload():
        d = request.get_json()
        if not isinstance(d, dict):
            abort(400, description="Expected a JSON object.")
        return d

    def summary(aid):
        a = store.account(aid)
        with store.connect() as db:
            n = db.execute("SELECT COUNT(*) FROM queue WHERE account=?", (aid,)).fetchone()[0]
        return {**{k: a[k] for k in ("id", "email", "provider", "paused", "status", "folders")}, "pending": n}

    @app.get("/api/accounts")
    def accounts():
        with store.connect() as db:
            ids = [r[0] for r in db.execute("SELECT id FROM accounts ORDER BY rowid")]
        return jsonify([summary(i) for i in ids])

    @app.post("/api/accounts")
    def add_account():
        d = payload()
        kind = d.get("provider")
        if kind == "outlook":
            cid = str(uuid.UUID(d["clientId"]))
            flow = public_client(store, cid).initiate_auth_code_flow(
                SCOPES, redirect_uri=REDIRECT, prompt="select_account"
            )
            flows[flow["state"]] = (time.monotonic(), cid, flow)
            return jsonify(url=flow["auth_uri"])
        if kind not in {"imap", "proton"}:
            raise ValueError("Choose a provider.")
        a = {k: clean_text(d.get(k), 512) for k in ("email", "username", "imapHost", "smtpHost")}
        oauth = kind == "imap" and d.get("auth") == "oauth"
        if not oauth and (not isinstance(d.get("password"), str) or not d["password"]):
            raise ValueError("Enter the mailbox or Bridge password.")
        a.update(provider=kind)
        a["saveSent"] = kind == "imap" and d.get("saveSent") is True
        if not oauth:
            a["password"] = d["password"]
        for protocol in ("imap", "smtp"):
            a[protocol + "Port"] = int(d[protocol + "Port"])
            a[protocol + "Tls"] = d[protocol + "Tls"]
            if not 1 <= a[protocol + "Port"] <= 65535 or a[protocol + "Tls"] not in {"TLS", "STARTTLS"}:
                raise ValueError("Check the connection settings.")
        if kind == "proton":
            a["certificate"] = clean_text(d.get("certificate"), 16384)
            if "PRIVATE KEY" in a["certificate"]:
                raise ValueError("Choose only the public Bridge certificate.")
        tls_context(a)
        if oauth:
            url, state, session = begin_imap_oauth(a, d)
            imap_flows[state] = (time.monotonic(), a, session)
            return jsonify(url=url)
        aid = connect_imap(a, ImapMail(a))
        return jsonify(id=aid), 201

    def connect_imap(a, adapter):
        with adapter.session() as client:
            folders = adapter.folders(client)
        with store.connect(True) as db:
            for row in db.execute("SELECT id,data FROM accounts"):
                old = store.unpack(row["data"])
                if all(old.get(k) == a[k] for k in ("provider", "imapHost", "imapPort", "username")):
                    db.execute(
                        "UPDATE accounts SET data=?,folders=? WHERE id=?",
                        (store.pack(a), store.pack(folders), row["id"]),
                    )
                    sync.wake.set()
                    return row["id"]
        aid = store.add_account(a, folders)
        sync.wake.set()
        return aid

    @app.get("/auth/imap")
    def imap_callback():
        saved = imap_flows.pop(request.args.get("state"), None)
        if not saved or time.monotonic() - saved[0] > 900 or not request.args.get("code"):
            raise ValueError("Sign-in did not complete. Start again in Accounts.")
        _, a, oauth = saved
        with oauth:
            token = oauth.fetch_token(
                a["tokenUrl"],
                code=request.args["code"],
                include_client_id=True,
                client_secret=a["clientSecret"] or None,
                timeout=25,
            )
        a["oauthToken"] = dict(token)
        aid = connect_imap(a, ImapMail(a, lambda: token["access_token"]))
        return redirect("/?account=" + aid)

    @app.get("/auth/callback")
    def callback():
        saved = flows.pop(request.args.get("state"), None)
        if not saved or time.monotonic() - saved[0] > 900:
            raise ValueError("Sign-in expired. Start again in Accounts.")
        _, cid, flow = saved
        app_client = public_client(store, cid)
        result = app_client.acquire_token_by_auth_code_flow(flow, request.args.to_dict())
        if "access_token" not in result:
            raise ValueError("Microsoft sign-in did not complete. Return to Accounts to reconnect.")
        claims = result["id_token_claims"]
        email = claims.get("preferred_username", "")
        # MSAL uses the subject as the local account ID when the object ID is absent.
        local_id = claims.get("oid") or claims.get("sub")
        user = next(
            (
                u
                for u in app_client.get_accounts()
                if local_id
                and u.get("local_account_id") == local_id
                and u.get("username", "").casefold() == email.casefold()
            ),
            None,
        )
        if not user:
            raise ValueError("Microsoft account could not be identified.")
        a = {"provider": "outlook", "email": email, "homeId": user["home_account_id"], "clientId": cid}
        with store.connect() as db:
            existing = [
                (r["id"], store.unpack(r["data"])) for r in db.execute("SELECT id,data FROM accounts")
            ]
        aid = next((i for i, old in existing if old.get("homeId") == a["homeId"]), None)
        if aid:
            with store.connect(True) as db:
                db.execute("UPDATE accounts SET data=? WHERE id=?", (store.pack(a), aid))
        else:
            aid = store.add_account(a)
        sync.wake.set()
        return redirect("/?account=" + aid)

    @app.post("/api/<aid>/sync")
    def sync_now(aid):
        store.account(aid)
        d = payload()
        with store.connect(True) as db:
            if "paused" in d:
                db.execute("UPDATE accounts SET paused=? WHERE id=?", (bool(d["paused"]), aid))
            if d.get("retry"):
                db.execute(
                    "UPDATE queue SET state='pending',due=0 WHERE account=? AND id=?", (aid, int(d["retry"]))
                )
        sync.wake.set()
        return jsonify(summary(aid))

    @app.get("/api/<aid>/mail")
    def mail(aid):
        account = store.account(aid)
        folder = request.args.get("folder", "Inbox")
        query = request.args.get("q", "").casefold()
        offset = max(0, int(request.args.get("offset", 0)))
        all_folders = request.args.get("everywhere") == "1" and bool(query)
        label = not all_folders and any(
            f["id"] == folder and f["role"] == "label" for f in account["folders"]
        )
        with store.connect() as db:
            if account["provider"] == "proton" and (all_folders or label):
                sql = "SELECT * FROM (" + bridge_rows("account=?") + ") WHERE copy_number=1"
                args = [aid]
            else:
                where = "account=?" if all_folders else "account=? AND folder=?"
                args = [aid] if all_folders else [aid, folder]
                sql = "SELECT id,summary FROM messages WHERE " + where
            sql += " ORDER BY received DESC,id"
            rows = (
                db.execute(sql, args)
                if query or label
                else db.execute(sql + " LIMIT 100 OFFSET ?", [*args, offset])
            )
            result = []
            for row in rows:
                m = store.unpack(row["summary"])
                if label and folder not in (m.get("categories") or []):
                    continue
                sender = (m.get("from") or {}).get("emailAddress", {})
                if (
                    query
                    and query
                    not in " ".join(str(s or "") for s in (m["subject"], *sender.values())).casefold()
                ):
                    full = store.message(db, aid, row["id"])
                    if query not in (full.get("body") or {}).get("content", "").casefold():
                        continue
                if (query or label) and offset:
                    offset -= 1
                    continue
                result.append(m)
                if len(result) == 100:
                    break
        return jsonify(result)

    @app.get("/api/<aid>/mail/<mid>")
    def message(aid, mid):
        with store.connect() as db:
            m = store.message(db, aid, mid)
        m["attachments"] = [{"name": a["name"], "index": i} for i, a in enumerate(m.get("attachments", []))]
        return jsonify(m)

    @app.get("/api/<aid>/mail/<mid>/conversation")
    def conversation(aid, mid):
        where = "account=? AND thread=(SELECT thread FROM messages WHERE account=? AND id=?)"
        if store.account(aid)["provider"] == "proton":
            sql = "SELECT * FROM (" + bridge_rows(where) + ") WHERE copy_number=1"
        else:
            sql = "SELECT summary,folder,received,id FROM messages WHERE " + where
        with store.connect() as db:
            rows = db.execute(sql + " ORDER BY received,id", (aid, aid, mid))
            return jsonify([dict(store.unpack(r["summary"]), folder=r["folder"]) for r in rows])

    @app.get("/api/<aid>/mail/<mid>/attachments")
    def attachments(aid, mid):
        a = store.account(aid)
        with store.connect() as db:
            m = store.message(db, aid, mid)
            remote = db.execute("SELECT remote FROM messages WHERE id=?", (mid,)).fetchone()[0]
        files = m.get("attachments", [])
        if a["provider"] == "outlook" and m.get("hasAttachments") and "attachments" not in m:
            if a["paused"]:
                raise ValueError("Reconnect to download these attachments.")
            graph = GraphMail(store, a)
            with graph.session() as c:
                files = [
                    f
                    for f in graph.pages(c, "/me/messages/" + quote(remote, safe="") + "/attachments")
                    if "contentBytes" in f
                ]
            with store.connect(True) as db:
                fresh = store.message(db, aid, mid)
                fresh["attachments"] = files
                store.save_message(db, aid, remote, fresh)
        return jsonify(files)

    @app.get("/api/<aid>/mail/<mid>/formatted")
    def formatted(aid, mid):
        a = store.account(aid)
        with store.connect() as db:
            m = store.message(db, aid, mid)
            remote = db.execute("SELECT remote FROM messages WHERE id=?", (mid,)).fetchone()[0]
        if "html" in m or a["provider"] != "outlook":
            return jsonify(html=m.get("html", ""))
        if a["paused"]:
            raise ValueError("Reconnect to download the formatted version.")
        adapter = GraphMail(store, a)
        with adapter.session() as c:
            result = adapter.req(
                c,
                "GET",
                "/me/messages/" + quote(remote, safe=""),
                params={"$select": "body"},
                headers={"Prefer": 'IdType="ImmutableId", outlook.body-content-type="html"'},
            )
        html = safe_html(result["body"]["content"]) if result["body"]["contentType"].lower() == "html" else ""
        with store.connect(True) as db:
            fresh = store.message(db, aid, mid)
            fresh["html"] = html
            store.save_message(db, aid, remote, fresh)
        return jsonify(html=html)

    def check_target(a, action):
        if action["type"] == "move" and action.get("value") not in [
            f["id"] for f in a["folders"] if f["role"] != "label"
        ]:
            raise ValueError("Choose an existing destination folder.")
        if (
            action["type"] == "categorize"
            and a["provider"] == "proton"
            and action.get("value") not in [f["id"] for f in a["folders"] if f["role"] == "label"]
        ):
            raise ValueError("Choose an existing Proton label.")

    @app.post("/api/<aid>/mail/<mid>/action")
    def action(aid, mid):
        d = payload()
        if d.get("type") not in ACTIONS | {"unflag"}:
            raise ValueError("Unknown action.")
        if d["type"] == "categorize":
            clean_text(d.get("value"))
        check_target(store.account(aid), d)
        with store.connect(True) as db:
            m = store.message(db, aid, mid)
            store.apply(db, aid, m, d)
            remote = db.execute("SELECT remote FROM messages WHERE id=?", (mid,)).fetchone()[0]
            store.save_message(db, aid, remote, m)
        sync.wake.set()
        return jsonify(ok=True)

    @app.get("/api/<aid>/rules")
    def rules(aid):
        return jsonify(store.rules(aid))

    @app.post("/api/<aid>/rules")
    def save_rule(aid):
        d = payload()
        rule = validate(d)
        a = store.account(aid)
        if rule["enabled"]:
            for action in rule["actions"]:
                check_target(a, action)
        with store.connect(True) as db:
            if d.get("id"):
                row = db.execute(
                    "UPDATE rules SET data=? WHERE account=? AND id=?", (store.pack(rule), aid, d["id"])
                )
                if not row.rowcount:
                    raise KeyError("Rule not found.")
            else:
                db.execute(
                    """INSERT INTO rules SELECT ?,?,COALESCE(MAX(position),0)+1,? FROM rules WHERE account=?""",
                    (aid, uid(), store.pack(rule), aid),
                )
        return jsonify(ok=True)

    @app.post("/api/<aid>/rules/order")
    def order(aid):
        ids = payload()["ids"]
        with store.connect(True) as db:
            if sorted(ids) != sorted(r["id"] for r in store.rules(aid, db)):
                raise ValueError("Rules changed. Refresh and try again.")
            db.executemany(
                "UPDATE rules SET position=? WHERE account=? AND id=?",
                [(i, aid, r) for i, r in enumerate(ids)],
            )
        return jsonify(ok=True)

    @app.delete("/api/<aid>/rules/<rid>")
    def delete_rule(aid, rid):
        with store.connect(True) as db:
            db.execute("DELETE FROM rules WHERE account=? AND id=?", (aid, rid))
        return jsonify(ok=True)

    @app.post("/api/<aid>/rules/run")
    def run_rules(aid):
        d = payload()
        with store.connect(True) as db:
            m = store.message(db, aid, d["message"])
            if "draftRule" in d:
                return jsonify(evaluate([validate(d["draftRule"])], m))
            if not d.get("apply"):
                return jsonify(evaluate(store.rules(aid, db), m))
            result = store.run_rules(db, aid, m)
            remote = db.execute("SELECT remote FROM messages WHERE id=?", (m["id"],)).fetchone()[0]
            store.save_message(db, aid, remote, m)
        sync.wake.set()
        return jsonify(result)

    @app.post("/api/<aid>/rules/folder")
    def folder_rules(aid):
        d = payload()
        apply = d.get("apply") is True
        count = matched = 0
        label = any(f["role"] == "label" and f["id"] == d["folder"] for f in store.account(aid)["folders"])
        with store.connect(write=apply) as db:
            rules = store.rules(aid, db)
            if label:
                rows = [
                    r
                    for r in db.execute(
                        "SELECT * FROM (" + bridge_rows("account=?") + ") WHERE copy_number=1", (aid,)
                    )
                    if d["folder"] in (store.unpack(r["summary"]).get("categories") or [])
                ]
            else:
                rows = db.execute(
                    "SELECT id FROM messages WHERE account=? AND folder=?", (aid, d["folder"])
                ).fetchall()
            for row in rows:
                message = store.message(db, aid, row["id"])
                count += 1
                result = evaluate(rules, message)
                if not result["actions"]:
                    continue
                matched += 1
                if apply:
                    for action in result["actions"]:
                        store.apply(db, aid, message, action)
                    remote = db.execute(
                        "SELECT remote FROM messages WHERE id=?", (message["id"],)
                    ).fetchone()[0]
                    store.save_message(db, aid, remote, message)
                    store.history(db, aid, {"subject": message["subject"], **result})
        if apply:
            sync.wake.set()
        return jsonify(checked=count, matched=matched)

    @app.post("/api/<aid>/folders")
    def create_folder(aid):
        a = store.account(aid)
        name = clean_text(payload().get("name"), 120)
        if a["paused"] and aid != "sample":
            raise ValueError("Reconnect to create a server folder.")
        if a["provider"] == "proton" and not name.casefold().startswith("folders/"):
            name = "Folders/" + name
        if any(f["name"].casefold() == name.casefold() for f in a["folders"]):
            raise ValueError("This folder already exists.")
        if aid == "sample":
            folder = {"id": name, "name": name, "role": ""}
        else:
            adapter = provider(store, a)
            with adapter.session() as client:
                if a["provider"] == "outlook":
                    result = adapter.req(client, "POST", "/me/mailFolders", json={"displayName": name})
                    folder = {"id": result["id"], "name": result["displayName"], "role": ""}
                else:
                    client.create_folder(name)
                    folder = {"id": name, "name": name, "role": ""}
        with store.connect(True) as db:
            row = db.execute("SELECT folders FROM accounts WHERE id=?", (aid,)).fetchone()
            folders = [f for f in store.unpack(row[0]) if f["id"] != folder["id"]]
            db.execute("UPDATE accounts SET folders=? WHERE id=?", (store.pack(folders + [folder]), aid))
        return jsonify(folder)

    @app.get("/api/<aid>/activity")
    def activity(aid):
        with store.connect() as db:
            history = [
                dict(store.unpack(r["data"]), stamp=r["stamp"])
                for r in db.execute(
                    "SELECT data,stamp FROM history WHERE account=? ORDER BY id DESC LIMIT 100", (aid,)
                )
            ]
            queue = [
                {
                    "id": r["id"],
                    "type": store.unpack(r["action"])["type"],
                    "state": r["state"],
                    "subject": store.message(db, aid, r["message"]).get("subject"),
                    "error": store.unpack(r["error"]),
                }
                for r in db.execute("SELECT * FROM queue WHERE account=? ORDER BY id LIMIT 200", (aid,))
            ]
        return jsonify(history=history, queue=queue)

    @app.post("/api/<aid>/activity/<int:job>/resolve")
    def resolve(aid, job):
        a = store.account(aid)
        if a["paused"]:
            raise ValueError("Reconnect to retrieve the server copy.")
        if not sync.lock.acquire(blocking=False):
            raise ValueError("A sync is in progress. Try again after it finishes.")
        try:
            with store.connect() as db:
                row = db.execute(
                    """SELECT q.message,m.remote FROM queue q JOIN messages m ON m.id=q.message
                                    WHERE q.account=? AND q.id=? AND q.state='review'""",
                    (aid, job),
                ).fetchone()
                if not row:
                    raise KeyError("Conflict no longer exists.")
                mid, remote = row
                watermark = db.execute(
                    "SELECT MAX(id) FROM queue WHERE account=? AND message=?", (aid, mid)
                ).fetchone()[0]
            adapter = provider(store, a)
            with adapter.session() as c:
                if a["provider"] == "proton":
                    adapter.load_labels(store, aid, c, adapter.folders(c))
                server = adapter.server_message(c, remote)
            with store.connect(True) as db:
                latest = db.execute(
                    "SELECT MAX(id) FROM queue WHERE account=? AND message=?", (aid, mid)
                ).fetchone()[0]
                if latest != watermark:
                    raise ValueError("New local changes arrived. Review the message again.")
                db.execute("DELETE FROM queue WHERE account=? AND message=?", (aid, mid))
                if server is None:
                    db.execute("DELETE FROM messages WHERE account=? AND id=?", (aid, mid))
                else:
                    store.save_message(db, aid, remote, dict(server, id=mid))
                    db.execute("UPDATE messages SET flagstamp=NULL WHERE id=?", (mid,))
        finally:
            sync.lock.release()
        sync.wake.set()
        return jsonify(ok=True)

    from .organizer import register

    register(app, store, payload)
    return app
