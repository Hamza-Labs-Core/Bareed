import logging
import threading
import time
from datetime import datetime

from imapclient.exceptions import (
    IMAPClientAbortError,
    IMAPClientError,
    IMAPClientReadOnlyError,
)

from .delivery import send_draft
from .graph import GraphMail
from .imap_mail import ImapMail, ReviewNeeded
from .imap_oauth import get_token

logger = logging.getLogger(__name__)


def provider(store, account):
    if account["provider"] == "outlook":
        return GraphMail(store, account)
    return ImapMail(account, (lambda: get_token(store, account)) if "oauthToken" in account else None)


class Synchronizer:
    def __init__(self, store):
        self.store = store
        self.wake = threading.Event()
        self.lock = threading.Lock()

    def drain(self, aid, adapter, client):
        store = self.store
        with store.connect() as db:
            pending = db.execute(
                """SELECT id,message,action,state,due,attempts FROM queue
                                    WHERE account=? ORDER BY id""",
                (aid,),
            ).fetchall()
        blocked = set()
        for item in pending:
            if store.account(aid)["paused"]:
                return
            mid = item["message"]
            if mid in blocked or item["state"] == "review" or item["due"] > time.time():
                blocked.add(mid)
                continue
            with store.connect() as db:
                m = store.message(db, aid, mid)
                remote = db.execute("SELECT remote FROM messages WHERE id=?", (mid,)).fetchone()[0]
            try:
                remote = adapter.apply(client, remote, store.unpack(item["action"]), m)
            except Exception as e:  # noqa: BLE001 - persist provider failures for this individual queue entry.
                blocked.add(mid)
                attempts = item["attempts"] + 1
                state = "review" if isinstance(e, ReviewNeeded) else "pending"
                if isinstance(e, IMAPClientError):
                    transient = isinstance(e, IMAPClientAbortError) and not isinstance(
                        e, IMAPClientReadOnlyError
                    )
                    if not transient and not any(
                        code in str(e).upper()
                        for code in ("[UNAVAILABLE]", "[INUSE]", "[SERVERBUG]", "[LIMIT]")
                    ):
                        state = "review"
                response = getattr(e, "response", None)
                delay = min(5 * 2 ** min(attempts, 8), 900)
                if response is not None:
                    if response.status_code in (400, 403, 404):
                        state = "review"
                    if response.headers.get("Retry-After", "").isdigit():
                        delay = max(delay, int(response.headers["Retry-After"]))
                with store.connect(True) as db:
                    db.execute(
                        "UPDATE queue SET attempts=?,state=?,due=?,error=? WHERE id=?",
                        (attempts, state, time.time() + delay, store.pack(str(e)), item["id"]),
                    )
                if response is not None and response.status_code == 429:
                    break
            else:
                with store.connect(True) as db:
                    db.execute("UPDATE messages SET remote=? WHERE id=? AND account=?", (remote, mid, aid))
                    db.execute("DELETE FROM queue WHERE id=? AND account=?", (item["id"], aid))

    def sync_account(self, aid):
        store = self.store
        account = store.account(aid)
        if account["paused"] or account["provider"] == "sample":
            return
        adapter = provider(store, account)
        with adapter.session() as client:
            if account["provider"] == "outlook":
                adapter.cleanup_failed_replies(client)
            self.drain(aid, adapter, client)
            folders = adapter.folders(client)
            with store.connect(True) as db:
                db.execute("UPDATE accounts SET folders=? WHERE id=?", (store.pack(folders), aid))
            if account["provider"] == "proton":
                adapter.load_labels(store, aid, client, folders)
            for folder in sorted(
                folders, key=lambda f: (f["role"] == "label", f["role"] != "inbox", f["id"])
            ):
                if store.account(aid)["paused"]:
                    return
                adapter.pull(store, aid, client, folder)
            if account["provider"] == "proton":
                # Older profiles cached each label as an ordinary mailbox. Retire rows
                # for deleted labels only after a successful refresh, preserving pending work.
                supported = {f["id"] for f in folders}
                with store.connect(True) as db:
                    for row in db.execute(
                        "SELECT DISTINCT folder FROM messages WHERE account=?", (aid,)
                    ).fetchall():
                        if row["folder"].casefold().startswith("labels/") and row["folder"] not in supported:
                            db.execute(
                                """DELETE FROM messages WHERE account=? AND folder=? AND NOT EXISTS
                                          (SELECT 1 FROM queue WHERE message=messages.id)""",
                                (aid, row["folder"]),
                            )
            self.drain(aid, adapter, client)

    def cycle(self):
        if not self.lock.acquire(blocking=False):
            return
        try:
            with self.store.connect() as db:
                ids = [r[0] for r in db.execute("SELECT id FROM accounts WHERE paused=0 AND id!='sample'")]
            for aid in ids:
                try:
                    self.sync_account(aid)
                    status = "Last synced " + datetime.now().astimezone().strftime("%H:%M")
                except Exception as e:  # noqa: BLE001 - one unavailable provider must not stop other accounts.
                    status = "Sync interrupted · " + str(e)[:240]
                with self.store.connect(True) as db:
                    db.execute("UPDATE accounts SET status=? WHERE id=?", (self.store.pack(status), aid))
        finally:
            self.lock.release()

    def start(self):
        def scheduled_loop():
            while True:
                try:
                    self.send_due()
                except Exception:
                    logger.exception("Scheduled mail worker interrupted")
                time.sleep(5)

        threading.Thread(target=scheduled_loop, daemon=True, name="scheduled-mail").start()

        def loop():
            while True:
                self.wake.clear()
                try:
                    self.cycle()
                except Exception:
                    logger.exception("Background sync interrupted")
                self.wake.wait(60)

        threading.Thread(target=loop, daemon=True, name="mail-sync").start()

    def send_due(self):
        with self.store.connect() as db:
            jobs = db.execute(
                """SELECT s.account,s.draft FROM scheduled s JOIN accounts a ON a.id=s.account
                               WHERE s.due<=? AND a.paused=0 ORDER BY s.due""",
                (time.time(),),
            ).fetchall()
        for aid, iid in jobs:
            try:
                send_draft(self.store, aid, iid, provider, due=True)
            except Exception:  # noqa: BLE001 - isolate a failed delivery from other scheduled drafts.
                logger.info("Scheduled mail was not confirmed; see the draft status")
