import argparse
import secrets
import socket
import webbrowser
from urllib.parse import urlencode

from waitress import serve

from bareed.app import create_app, profile_root
from bareed.storage import Database


def open_client(store, no_browser):
    ticket = store.launch_tickets.dumps(secrets.token_urlsafe(32))
    url = "http://localhost:8765/unlock?" + urlencode({"ticket": ticket})
    if no_browser:
        print("Open this single-use local sign-in link within 90 seconds:", url, flush=True)
    else:
        webbrowser.open(url)


def main():
    parser = argparse.ArgumentParser(description="Start the Bareed local mail client")
    parser.add_argument("--no-browser", action="store_true")
    parser.add_argument("--data-dir", help="Override the local profile directory")
    args = parser.parse_args()
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        if hasattr(socket, "SO_EXCLUSIVEADDRUSE"):
            listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        try:
            listener.bind(("127.0.0.1", 8765))
        except OSError as error:
            if error.errno not in (48, 98, 10048):
                raise
            open_client(Database(args.data_dir or profile_root()), args.no_browser)
            return
        listener.listen(64)
        app = create_app(args.data_dir)
        app.extensions["sync"].start()
        url = "http://localhost:8765"
        print(f"Bareed is running at {url}", flush=True)
        open_client(app.extensions["store"], args.no_browser)
        serve(app, sockets=[listener], threads=8, clear_untrusted_proxy_headers=True)


if __name__ == "__main__":
    main()
