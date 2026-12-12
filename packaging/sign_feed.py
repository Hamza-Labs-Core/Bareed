"""Create or use the local Windows release signing identity. Never print private material."""

import argparse
import hashlib
import json
import os
import tomllib
from pathlib import Path

import win32crypt
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

root = Path(__file__).resolve().parents[1]
public = root / "packaging/update.pub"
private = Path(os.environ["LOCALAPPDATA"]) / "BareedRelease" / "update.dpapi"
parser = argparse.ArgumentParser()
parser.add_argument("--init", action="store_true")
parser.add_argument("directory", type=Path, nargs="?")
args = parser.parse_args()
if args.init:
    if public.exists() or private.exists():
        raise SystemExit("Refusing to replace an existing release key")
    private.parent.mkdir(exist_ok=True)
    key = Ed25519PrivateKey.generate()
    with private.open("xb") as f:
        f.write(
            win32crypt.CryptProtectData(
                key.private_bytes_raw(), "Bareed releases", None, None, None, 1
            )
        )
    public.write_text(
        key.public_key().public_bytes_raw().hex() + "\n", encoding="ascii"
    )
    raise SystemExit()
if not args.directory:
    parser.error("Pass the directory containing all three installer binaries")
raw = win32crypt.CryptUnprotectData(private.read_bytes(), None, None, None, 1)[1]
key = Ed25519PrivateKey.from_private_bytes(raw)
if key.public_key().public_bytes_raw().hex() != public.read_text().strip():
    raise SystemExit("Wrong release signing key")
version = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8-sig"))[
    "package"
]["version"]
assets = {}
for target in ["windows-x64", "macos-arm64", "linux-x64"]:
    suffix = ".exe" if target.startswith("windows") else ""
    file = args.directory / f"BareedSetup-{version}-{target}{suffix}"
    if not 0 < file.stat().st_size <= 100 * 1024 * 1024:
        raise SystemExit(f"Invalid size for {file}")
    assets[target] = {
        "sha256": hashlib.sha256(file.read_bytes()).hexdigest(),
        "size": file.stat().st_size,
    }
body = json.dumps({"version": version, "assets": assets}, separators=(",", ":"))
envelope = {"body": body, "signature": key.sign(body.encode()).hex()}
(root / "website/update.json").write_text(json.dumps(envelope) + "\n", encoding="ascii")
