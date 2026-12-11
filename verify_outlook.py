"""Check live Outlook behavior through Bareed using a connected test mailbox."""

import argparse
import re
import secrets
import time
from datetime import UTC, datetime, timedelta

from requests import RequestException

from bareed.app import create_app, profile_root
from bareed.graph import GraphMail


def result(response):
    data = response.get_json()
    if response.status_code >= 400:
        raise ValueError(f"Bareed returned HTTP {response.status_code}: {data.get('error', '')}")
    return data


def calendars(client, path, address):
    catalog = result(client.get(path + "/calendars"))
    if catalog["source"] != "Microsoft 365":
        raise ValueError("Bareed could not refresh the calendar list from Microsoft.")
    shared = [
        row
        for row in catalog["calendars"]
        if row["id"] != "default"
        and (row.get("owner") or {}).get("address")
        and row["owner"]["address"].casefold() != address.casefold()
    ]
    if not shared:
        raise ValueError("No accepted calendar with another owner was visible in this mailbox.")
    for row in shared:
        agenda = result(client.get(path + "/items/calendar", query_string={"calendar": row["id"]}))
        if agenda["source"] != "Microsoft 365":
            raise ValueError("A shared calendar returned cached data. Its live agenda is unverified.")
    print(f"Passed: Bareed opened {len(shared)} shared calendar(s) directly from Microsoft.")


def delivery(client, path, graph, session, address):
    subject = "Bareed scheduled delivery check " + secrets.token_hex(8)
    draft = result(
        client.post(
            path + "/items/drafts",
            json={"subject": subject, "to": address, "body": "Self-addressed Bareed delivery verification."},
        )
    )
    due = (datetime.now(UTC) + timedelta(minutes=2)).replace(microsecond=0)
    result(client.post(path + "/send/" + draft["id"], json={"mode": "server", "when": due.isoformat()}))
    print(f"Submitted one self-addressed message, due {due.isoformat()}. Checking the Inbox.", flush=True)
    deadline = time.monotonic() + 420
    while time.monotonic() < deadline:
        messages = graph.req(
            session,
            "GET",
            "/me/mailFolders/inbox/messages",
            params={"$filter": f"subject eq '{subject}'", "$select": "receivedDateTime", "$top": 2},
        )["value"]
        if messages:
            received = datetime.fromisoformat(messages[0]["receivedDateTime"])
            if len(messages) > 1:
                raise ValueError("The Inbox contains two copies of the scheduled message.")
            if received < due or datetime.now(UTC) < due:
                raise ValueError(
                    f"The message arrived early. Graph reports receipt at {received.isoformat()}."
                )
            print(f"Passed: Microsoft reports Inbox receipt at {received.isoformat()}.")
            return
        time.sleep(5)
    raise ValueError(
        "No matching message appeared in the Inbox within seven minutes. Delivery is unverified."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "check",
        choices=["calendar", "delivery"],
        help="Read existing shared calendars, or send one scheduled message to yourself.",
    )
    parser.add_argument(
        "--account", help="Connected Outlook test mailbox address, required if there are several."
    )
    parser.add_argument("--data-dir", help="Bareed profile directory")
    args = parser.parse_args()
    app = create_app(args.data_dir or profile_root())
    store = app.extensions["store"]
    client = app.test_client()
    ticket = store.launch_tickets.dumps(secrets.token_hex(32))
    page = client.get("/unlock", query_string={"ticket": ticket}, follow_redirects=True)
    client.environ_base["HTTP_X_BAREED"] = re.search(
        r'<meta name="bareed-token" content="([^"]+)">', page.get_data(as_text=True)
    ).group(1)
    accounts = [
        a
        for a in result(client.get("/api/accounts"))
        if a["provider"] == "outlook"
        and (not args.account or args.account.casefold() == a["email"].casefold())
    ]
    if not accounts:
        parser.exit(2, "No matching Outlook account is connected. Sign in under Accounts and sync.\n")
    if len(accounts) > 1:
        parser.exit(2, "Several Outlook accounts are connected. Select the test mailbox with --account.\n")
    account = accounts[0]
    if account["paused"]:
        parser.exit(2, "The selected account is paused. Reconnect it in Bareed.\n")
    path = "/api/" + account["id"]
    graph = GraphMail(store, store.account(account["id"]))
    try:
        with graph.session() as session:
            address = graph.req(session, "GET", "/me", params={"$select": "mail"}).get("mail")
            if not address:
                raise ValueError("Microsoft did not return a primary mailbox address.")
            if args.check == "calendar":
                calendars(client, path, address)
            else:
                delivery(client, path, graph, session, address)
    except (ValueError, RequestException) as error:
        parser.exit(1, f"Verification incomplete: {error}\n")


if __name__ == "__main__":
    main()
