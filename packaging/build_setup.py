"""Run after cargo build --release (and package.sh on Unix)."""

import argparse
import os
import shutil
import subprocess
import tarfile
import tomllib
from pathlib import Path

root = Path(__file__).resolve().parents[1]
os.chdir(root)
parser = argparse.ArgumentParser()
parser.add_argument("target", choices=["macos-arm64", "windows-x64", "linux-x64"])
parser.add_argument("--test", action="store_true")
args = parser.parse_args()
version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]
dist = root / "dist"
dist.mkdir(exist_ok=True)
folder = dist / f"Bareed-{version}-{args.target}"
windows = args.target == "windows-x64"
if windows:
    (folder / "bareed").mkdir(parents=True, exist_ok=True)
    shutil.copy2("target/release/bareed-desktop.exe", folder / "Bareed.exe")
    for name in [
        "README.md",
        "Setup mail providers.cmd",
        "desktop_transport.py",
        "requirements.txt",
        "bareed/graph.py",
        "bareed/imap_mail.py",
        "bareed/formatting.py",
    ]:
        shutil.copy2(name, folder / name)
    (folder / ".bareed-version").write_text(version)
if args.target == "macos-arm64":
    folder = folder / "Bareed.app"
payload = dist / f"{args.target}.tgz"
with tarfile.open(payload, "w:gz") as tar:
    if windows:
        for name in [
            "Bareed.exe",
            ".bareed-version",
            "README.md",
            "Setup mail providers.cmd",
            "desktop_transport.py",
            "requirements.txt",
            "bareed/graph.py",
            "bareed/imap_mail.py",
            "bareed/formatting.py",
        ]:
            tar.add(folder / name, "app/" + name)
    else:
        tar.add(folder, "app")
env = dict(os.environ, BAREED_PAYLOAD=str(payload))
flags = ["--release", "--locked", "--features", "installer", "--bin", "bareed-setup"]
subprocess.run(["cargo", "build", *flags], env=env, check=True)
ext = ".exe" if windows else ""
out = dist / f"BareedSetup-{version}-{args.target}{ext}"
shutil.copy2(f"target/release/bareed-setup{ext}", out)
if args.target == "macos-arm64":
    subprocess.run(["codesign", "--force", "--sign", "-", out], check=True)
    subprocess.run(["codesign", "--verify", out], check=True)
if not windows:
    bundle = dist / (out.name + ".tar.gz")
    if args.target == "macos-arm64":
        app = dist / "Bareed Setup.app"
        mac = app / "Contents/MacOS"
        mac.mkdir(parents=True, exist_ok=True)
        shutil.copy2(out, mac / "BareedSetup")
        resources = app / "Contents/Resources"
        resources.mkdir(exist_ok=True)
        shutil.copy2(
            folder / "Contents/Resources/Bareed.icns", resources / "Bareed.icns"
        )
        info = (
            Path("packaging/Info.plist")
            .read_text()
            .replace("dev.hamzalabs.bareed", "dev.hamzalabs.bareed.setup")
            .replace("<string>Bareed</string>", "<string>BareedSetup</string>")
        )
        (app / "Contents/Info.plist").write_text(info)
        subprocess.run(["codesign", "--force", "--sign", "-", app], check=True)
        subprocess.run(["codesign", "--verify", app], check=True)
    else:
        app = out
    with tarfile.open(bundle, "w:gz") as tar:
        tar.add(app, app.name)
if args.test:
    subprocess.run(["cargo", "test", *flags], env=env, check=True)
print(out)
