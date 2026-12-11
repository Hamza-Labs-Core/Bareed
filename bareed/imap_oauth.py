import threading
import time
from urllib.parse import urlsplit

from requests_oauthlib import OAuth2Session

from .rules import clean_text

REDIRECT = "http://localhost:8765/auth/imap"
refresh_lock = threading.Lock()


def begin(config, fields):
    for name in ("clientId", "authorizeUrl", "tokenUrl", "scope"):
        config[name] = clean_text(fields.get(name), 2048)
    for name in ("authorizeUrl", "tokenUrl"):
        url = urlsplit(config[name])
        if url.scheme != "https" or not url.hostname or url.username or url.password:
            raise ValueError("OAuth endpoints must use HTTPS.")
    config["clientSecret"] = fields.get("clientSecret", "")
    oauth = OAuth2Session(
        config["clientId"], scope=config["scope"].split(), redirect_uri=REDIRECT, pkce="S256"
    )
    params = (
        {"access_type": "offline", "prompt": "consent"}
        if urlsplit(config["authorizeUrl"]).hostname == "accounts.google.com"
        else {}
    )
    url, state = oauth.authorization_url(config["authorizeUrl"], **params)
    return url, state, oauth


def get_token(store, account):
    with refresh_lock:
        with store.connect() as db:
            row = db.execute("SELECT data FROM accounts WHERE id=?", (account["id"],)).fetchone()
            current = store.unpack(row[0])
        token = current["oauthToken"]
        if float(token.get("expires_at", float("inf"))) > time.time() + 90:
            return token["access_token"]
        if not token.get("refresh_token"):
            raise ValueError("OAuth sign-in expired. Reconnect the mailbox.")
        with OAuth2Session(current["clientId"], token=token) as oauth:
            fresh = oauth.refresh_token(
                current["tokenUrl"],
                client_id=current["clientId"],
                **({"client_secret": current["clientSecret"]} if current.get("clientSecret") else {}),
                timeout=25,
            )
        current["oauthToken"] = dict(fresh)
        with store.connect(True) as db:
            db.execute("UPDATE accounts SET data=? WHERE id=?", (store.pack(current), account["id"]))
        return fresh["access_token"]
