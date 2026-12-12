"""Validate the public feed and download links before deploying the website."""

import json
import re
import subprocess
import tempfile
from pathlib import Path

root = Path(__file__).resolve().parents[1]
envelope = json.loads((root / "website/update.json").read_bytes())
public = bytes.fromhex((root / "packaging/update.pub").read_text())
with tempfile.TemporaryDirectory() as tmp:
    files = Path(tmp)
    # RFC 8410 SubjectPublicKeyInfo header for an Ed25519 verification key.
    (files / "public.der").write_bytes(
        bytes.fromhex("302a300506032b6570032100") + public
    )
    (files / "signature").write_bytes(bytes.fromhex(envelope["signature"]))
    (files / "payload").write_bytes(envelope["body"].encode())
    subprocess.run(
        [
            "openssl",
            "pkeyutl",
            "-verify",
            "-pubin",
            "-inkey",
            "public.der",
            "-keyform",
            "DER",
            "-rawin",
            "-in",
            "payload",
            "-sigfile",
            "signature",
        ],
        cwd=tmp,
        check=True,
    )
manifest = json.loads(envelope["body"])
version = manifest["version"]
if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
    raise SystemExit("Unexpected release version")
html = (root / "website/index.html").read_text(encoding="utf8")
for target in ("windows-x64", "linux-x64", "macos-arm64"):
    asset = manifest["assets"][target]
    if (
        not re.fullmatch(r"[a-f0-9]{64}", asset["sha256"])
        or not 0 < asset["size"] <= 104857600
    ):
        raise SystemExit(f"Invalid asset for {target}")
    suffix = ".exe" if target == "windows-x64" else ".tar.gz"
    url = f"https://github.com/Hamza-Labs-Core/Bareed/releases/download/v{version}/BareedSetup-{version}-{target}{suffix}"
    if url not in html:
        raise SystemExit(f"Missing setup link for {target}")
