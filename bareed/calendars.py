from datetime import UTC, datetime, timedelta
from urllib.parse import quote

from flask import abort, jsonify, request
from requests import HTTPError

from .graph import GraphMail
from .recurrence import as_utc, instant, visible
from .rules import clean_text
from .storage import uid

DEFAULT = {"id": "default", "name": "Calendar", "isDefaultCalendar": True, "canEdit": True, "canShare": False}
ROLES = {
    "none",
    "freeBusyRead",
    "limitedRead",
    "read",
    "write",
    "delegateWithoutPrivateEventAccess",
    "delegateWithPrivateEventAccess",
}


def calendar_path(cid):
    return "/me/calendar" if cid == "default" else "/me/calendars/" + quote(cid, safe="")


def cache_kind(cid):
    return "calendar" if cid == "default" else "calendar:" + cid


def saved_calendar(store, db, aid, cid):
    row = db.execute(
        "SELECT data FROM items WHERE account=? AND kind='calendars' AND id=?", (aid, cid)
    ).fetchone()
    return store.unpack(row[0]) if row else (DEFAULT if cid == "default" else None)


def access_details(cal):
    if cal is None:
        return None
    return (
        cal["id"],
        (cal.get("owner") or {}).get("address"),
        cal.get("canEdit"),
        cal.get("canShare"),
        cal.get("canViewPrivateItems"),
    )


def denied(error):
    return (
        isinstance(error, HTTPError)
        and error.response is not None
        and error.response.status_code in (403, 404)
    )


def catalog(store, aid):
    with store.connect() as db:
        rows = db.execute("SELECT id,data FROM items WHERE account=? AND kind='calendars'", (aid,)).fetchall()
    calendars = [dict(store.unpack(r["data"]), id=r["id"]) for r in rows]
    return calendars if any(c["id"] == "default" for c in calendars) else [DEFAULT, *calendars]


def context(store, aid, write=False):
    cid = request.args.get("calendar", "default")
    with store.connect() as db:
        cal = saved_calendar(store, db, aid, cid)
    if not cal:
        raise KeyError("Calendar not found.")
    if write and not cal.get("canEdit"):
        raise ValueError("This calendar is read-only.")
    return cid


def agenda(store, aid):
    a = store.account(aid)
    cid = context(store, aid)
    kind = cache_kind(cid)
    now = datetime.now(UTC)
    after, before = now - timedelta(days=90), now + timedelta(days=365)
    source = "Local"
    if a["provider"] == "outlook":
        source = "Cached · offline"
        if not a["paused"]:
            graph = GraphMail(store, a)
            with store.connect() as db:
                access_before = access_details(saved_calendar(store, db, aid, cid))
            try:
                with graph.session() as c:
                    rows = list(
                        graph.pages(
                            c,
                            calendar_path(cid) + "/calendarView",
                            {"startDateTime": after.isoformat(), "endDateTime": before.isoformat()},
                        )
                    )
                with store.connect(True) as db:
                    if access_before is None or access_before != access_details(
                        saved_calendar(store, db, aid, cid)
                    ):
                        abort(409, "Calendar permissions changed. Refresh the calendar.")
                    db.execute("DELETE FROM items WHERE account=? AND kind=?", (aid, kind))
                    db.executemany(
                        "INSERT INTO items VALUES(?,?,?,?)",
                        [(aid, kind, r["id"], store.pack(r)) for r in rows],
                    )
                source = "Microsoft 365"
            except (OSError, ValueError, RuntimeError) as e:
                if denied(e):
                    with store.connect(True) as db:
                        db.execute("DELETE FROM items WHERE account=? AND kind=?", (aid, kind))
                        db.execute(
                            "DELETE FROM items WHERE account=? AND kind='calendars' AND id=?", (aid, cid)
                        )
                    abort(e.response.status_code, "Microsoft no longer grants access to this calendar.")
                source = "Cached · " + str(e)[:160]
    with store.connect() as db:
        rows = [
            dict(store.unpack(r["data"]), id=r["id"])
            for r in db.execute("SELECT id,data FROM items WHERE account=? AND kind=?", (aid, kind))
        ]
    if a["provider"] != "outlook":
        rows = [occ for r in rows for occ in visible(r, after, before)]
    return jsonify(items=rows, source=source)


def register(app, store, payload):
    @app.get("/api/<aid>/calendars")
    def get_calendars(aid):
        a = store.account(aid)
        status = "Local"
        if a["provider"] == "outlook":
            status = "Cached · offline"
            if not a["paused"]:
                g = GraphMail(store, a)
                try:
                    with g.session() as c:
                        remote = list(
                            g.pages(
                                c,
                                "/me/calendars",
                                {
                                    "$select": "id,name,owner,canEdit,canShare,canViewPrivateItems,isDefaultCalendar"
                                },
                            )
                        )
                    rows = {("default" if r.get("isDefaultCalendar") else r["id"]): r for r in remote}
                    with store.connect(True) as db:
                        previous = db.execute(
                            "SELECT id,data FROM items WHERE account=? AND kind='calendars'", (aid,)
                        ).fetchall()
                        for old in previous:
                            if access_details(store.unpack(old["data"])) != access_details(
                                rows.get(old["id"])
                            ):
                                db.execute(
                                    "DELETE FROM items WHERE account=? AND kind=?", (aid, cache_kind(old[0]))
                                )
                        db.execute("DELETE FROM items WHERE account=? AND kind='calendars'", (aid,))
                        db.executemany(
                            "INSERT INTO items VALUES(?,?,?,?)",
                            [(aid, "calendars", key, store.pack(r)) for key, r in rows.items()],
                        )
                    status = "Microsoft 365"
                except (OSError, ValueError, RuntimeError) as e:
                    if denied(e):
                        with store.connect(True) as db:
                            db.execute(
                                "DELETE FROM items WHERE account=? AND (kind IN ('calendar','calendars') OR kind LIKE 'calendar:%')",
                                (aid,),
                            )
                        abort(e.response.status_code, "Microsoft no longer grants access to these calendars.")
                    status = "Cached · " + str(e)[:160]
        return jsonify(calendars=catalog(store, aid), source=status)

    @app.post("/api/<aid>/calendars")
    def create_calendar(aid):
        a = store.account(aid)
        name = clean_text(payload().get("name"), 150)
        if a["provider"] == "outlook":
            if a["paused"]:
                raise ValueError("Reconnect to create a Microsoft calendar.")
            g = GraphMail(store, a)
            with g.session() as c:
                row = g.req(c, "POST", "/me/calendars", json={"name": name})
        else:
            row = dict(DEFAULT, id=uid(), name=name, isDefaultCalendar=False)
        with store.connect(True) as db:
            db.execute(
                "INSERT OR REPLACE INTO items VALUES(?,?,?,?)", (aid, "calendars", row["id"], store.pack(row))
            )
        return jsonify(id=row["id"])

    @app.get("/api/<aid>/calendar-series/<path:iid>")
    def master(aid, iid):
        cid = context(store, aid)
        a = store.account(aid)
        if a["provider"] == "outlook":
            if a["paused"]:
                raise ValueError("Reconnect to edit the Outlook series.")
            g = GraphMail(store, a)
            with g.session() as c:
                row = g.req(c, "GET", calendar_path(cid) + "/events/" + quote(iid, safe=""))
        else:
            with store.connect() as db:
                result = db.execute(
                    "SELECT data FROM items WHERE account=? AND kind=? AND id=?", (aid, cache_kind(cid), iid)
                ).fetchone()
            if not result:
                raise KeyError("Series not found.")
            row = dict(store.unpack(result[0]), id=iid)
        row.pop("overrides", None)
        for field in ("start", "end"):
            row[field] = as_utc(instant(row[field]))
        return jsonify(row)

    @app.route("/api/<aid>/calendar-access", methods=["GET", "POST", "PATCH", "DELETE"])
    def access(aid):
        a = store.account(aid)
        cid = context(store, aid)
        cal = next(c for c in catalog(store, aid) if c["id"] == cid)
        if a["provider"] != "outlook" or a["paused"] or not cal.get("canShare"):
            raise ValueError("Sharing requires an online Outlook calendar with sharing permission.")
        g = GraphMail(store, a)
        path = calendar_path(cid) + "/calendarPermissions"
        with g.session() as c:
            if request.method == "GET":
                return jsonify(list(g.pages(c, path)))
            data = payload()
            if request.method == "DELETE":
                g.req(c, "DELETE", path + "/" + quote(clean_text(data["id"], 2048), safe=""))
            else:
                role = data.get("role")
                if role not in ROLES:
                    raise ValueError("Choose a supported calendar role.")
                if request.method == "POST":
                    if role not in {"read", "write"}:
                        raise ValueError("Choose view or edit permission for an Outlook.com invitation.")
                    g.req(
                        c,
                        "POST",
                        path,
                        json={"role": role, "emailAddress": {"address": clean_text(data["email"])}},
                    )
                else:
                    g.req(
                        c,
                        "PATCH",
                        path + "/" + quote(clean_text(data["id"], 2048), safe=""),
                        json={"role": role},
                    )
        return jsonify(ok=True)
