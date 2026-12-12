from datetime import UTC, datetime
from urllib.parse import quote

from flask import jsonify, request

from . import calendars, recurrence
from .delivery import future_time, send_draft
from .formatting import safe_html
from .graph import GraphMail
from .imap_mail import recipients
from .rules import clean_text
from .storage import uid
from .sync import provider


def register(app, store, payload):
    calendars.register(app, store, payload)

    def list_items(db, aid, kind):
        return [
            dict(store.unpack(r["data"]), id=r["id"])
            for r in db.execute(
                "SELECT id,data FROM items WHERE account=? AND kind=? ORDER BY rowid", (aid, kind)
            )
        ]

    def check_kind(kind):
        if kind not in {"people", "calendar", "tasks", "drafts"}:
            raise ValueError("Unknown collection.")

    @app.get("/api/<aid>/items/<kind>")
    def items(aid, kind):
        check_kind(kind)
        if kind == "calendar":
            return calendars.agenda(store, aid)
        a = store.account(aid)
        status = "Local"
        if a["provider"] == "outlook" and kind != "drafts" and not a["paused"]:
            g = GraphMail(store, a)
            try:
                with g.session() as c:
                    path = g.item_path(c, kind)
                    live = list(g.pages(c, path))
                with store.connect(True) as db:
                    db.execute("DELETE FROM items WHERE account=? AND kind=?", (aid, kind))
                    db.executemany(
                        "INSERT INTO items VALUES(?,?,?,?)",
                        [(aid, kind, r["id"], store.pack(r)) for r in live],
                    )
                status = "Microsoft 365"
            except (OSError, ValueError, RuntimeError) as e:
                status = "Cached · " + str(e)[:160]
        elif a["provider"] == "outlook" and kind != "drafts":
            status = "Cached · offline"
        with store.connect() as db:
            return jsonify(items=list_items(db, aid, kind), source=status)

    def item_data(kind, d):
        if kind == "tasks":
            value = {
                "title": clean_text(d.get("title")),
                "status": "completed" if d.get("done") else "notStarted",
            }
            if "due" in d:
                value["dueDateTime"] = (
                    {"dateTime": datetime.fromisoformat(d["due"]).isoformat(), "timeZone": "UTC"}
                    if d["due"]
                    else None
                )
            return value
        if kind == "people":
            addresses = recipients([clean_text(d.get("email"), 2048)])
            return {
                "displayName": clean_text(d.get("name")),
                "companyName": d.get("company", ""),
                "emailAddresses": [r["emailAddress"] for r in addresses],
            }
        if kind == "calendar":
            given = [datetime.fromisoformat(d[k]) for k in ("start", "end")]
            start, end = [t.astimezone(UTC) for t in given]
            if end <= start:
                raise ValueError("End time must follow start time.")
            all_day = d.get("allDay") is True
            if all_day:
                # Graph wants midnight-to-midnight dates as written, not shifted to UTC.
                start, end = [t.replace(tzinfo=None) for t in given]
                if any(t.time() != datetime.min.time() for t in (start, end)):
                    raise ValueError("All-day events start and end at midnight.")
            value = {
                "subject": clean_text(d.get("title")),
                "location": {"displayName": d.get("location", "")},
                "isAllDay": all_day,
                **{
                    k: {"dateTime": v.replace(tzinfo=None).isoformat(), "timeZone": "UTC"}
                    for k, v in (("start", start), ("end", end))
                },
            }
            if "attendees" in d:
                value["attendees"] = [dict(r, type="required") for r in recipients([d["attendees"]])]
            if "recurrence" in d:
                recurrence.prepare(value, d["recurrence"])
            return value
        draft = {
            k: d.get(k, [] if k == "attachments" else "")
            for k in ("to", "cc", "bcc", "subject", "body", "attachments", "replySource", "replyMethod")
        }
        draft["html"] = safe_html(d["html"]) if d.get("html") else ""
        return draft

    @app.post("/api/<aid>/items/<kind>")
    def save_item(aid, kind):
        check_kind(kind)
        a, d = store.account(aid), payload()
        value = item_data(kind, d)
        iid = d.get("id")
        cid = calendars.context(store, aid, write=True) if kind == "calendar" else None
        key = calendars.cache_kind(cid) if cid else kind
        if a["provider"] == "outlook" and kind != "drafts":
            if a["paused"]:
                raise ValueError("Reconnect to edit Microsoft organizer items.")
            g = GraphMail(store, a)
            with g.session() as c:
                path = calendars.calendar_path(cid) + "/events" if cid else g.item_path(c, kind)
                value = g.req(
                    c,
                    "PATCH" if iid else "POST",
                    path + ("/" + quote(iid, safe="") if iid else ""),
                    json=value,
                )
                iid = value["id"]
        iid = iid or uid()
        with store.connect(True) as db:
            existing = db.execute(
                "SELECT data FROM items WHERE account=? AND kind=? AND id=?", (aid, key, iid)
            ).fetchone()
            if (
                kind == "drafts"
                and existing
                and any(store.unpack(existing[0]).get(k) for k in ("delivery", "scheduledAt"))
            ):
                raise ValueError("Check the delivery status before editing this draft.")
            if cid and d.get("occurrenceDate") and a["provider"] != "outlook":
                if not existing:
                    raise KeyError("Series not found.")
                master = store.unpack(existing[0])
                if not master.get("recurrence"):
                    raise ValueError("This event is no longer recurring.")
                master.setdefault("overrides", {})[d["occurrenceDate"]] = value
                value = master
            elif existing and kind != "drafts":
                value = {**store.unpack(existing[0]), **value}
            db.execute("INSERT OR REPLACE INTO items VALUES(?,?,?,?)", (aid, key, iid, store.pack(value)))
        return jsonify(id=iid)

    @app.delete("/api/<aid>/items/<kind>/<path:iid>")
    def remove_item(aid, kind, iid):
        check_kind(kind)
        a = store.account(aid)
        cid = calendars.context(store, aid, write=True) if kind == "calendar" else None
        key = calendars.cache_kind(cid) if cid else kind
        if a["provider"] == "outlook" and kind != "drafts":
            if a["paused"]:
                raise ValueError("Reconnect to delete Microsoft organizer items.")
            g = GraphMail(store, a)
            with g.session() as c:
                path = calendars.calendar_path(cid) + "/events" if cid else g.item_path(c, kind)
                g.req(c, "DELETE", path + "/" + quote(iid, safe=""))
        with store.connect(True) as db:
            day = request.args.get("occurrenceDate")
            if cid and day and a["provider"] != "outlook":
                row = db.execute(
                    "SELECT data FROM items WHERE account=? AND kind=? AND id=?", (aid, key, iid)
                ).fetchone()
                if not row:
                    raise KeyError("Series not found.")
                master = store.unpack(row[0])
                if not master.get("recurrence"):
                    raise ValueError("This event is no longer recurring.")
                master.setdefault("overrides", {})[day] = None
                db.execute(
                    "UPDATE items SET data=? WHERE account=? AND kind=? AND id=?",
                    (store.pack(master), aid, key, iid),
                )
                return jsonify(ok=True)
            if kind == "drafts":
                db.execute("DELETE FROM scheduled WHERE account=? AND draft=?", (aid, iid))
            db.execute("DELETE FROM items WHERE account=? AND kind=? AND id=?", (aid, key, iid))
        return jsonify(ok=True)

    @app.post("/api/<aid>/calendar/<path:iid>/respond")
    def respond(aid, iid):
        a, d = store.account(aid), payload()
        response = d.get("response")
        if (
            a["provider"] != "outlook"
            or a["paused"]
            or response not in {"accept", "tentativelyAccept", "decline"}
        ):
            raise ValueError("Choose a response while connected to Outlook.")
        g = GraphMail(store, a)
        cid = calendars.context(store, aid, write=True)
        with g.session() as c:
            g.req(
                c,
                "POST",
                calendars.calendar_path(cid) + "/events/" + quote(iid, safe="") + "/" + response,
                json={"comment": d.get("comment", ""), "sendResponse": True},
            )
        return jsonify(ok=True)

    @app.post("/api/<aid>/send/<iid>")
    def send(aid, iid):
        d = payload()
        when = future_time(d["when"]) if "when" in d else None
        local = d.get("mode") == "local" and when is not None
        if when and d.get("mode") not in {"server", "local"}:
            raise ValueError("Choose a scheduling method.")
        if when and aid == "sample" and not local:
            raise ValueError("Sample mail uses the local scheduler.")
        send_draft(store, aid, iid, provider, when=when, local=local)
        return jsonify(ok=True)

    @app.post("/api/<aid>/drafts/<iid>/unschedule")
    def unschedule(aid, iid):
        with store.connect(True) as db:
            row = db.execute(
                "SELECT data FROM items WHERE account=? AND kind='drafts' AND id=?", (aid, iid)
            ).fetchone()
            if (
                not row
                or not db.execute("DELETE FROM scheduled WHERE account=? AND draft=?", (aid, iid)).rowcount
            ):
                raise ValueError("This message is no longer waiting to send.")
            draft = store.unpack(row[0])
            draft.pop("scheduledAt", None)
            db.execute(
                "UPDATE items SET data=? WHERE account=? AND kind='drafts' AND id=?",
                (store.pack(draft), aid, iid),
            )
        return jsonify(ok=True)
