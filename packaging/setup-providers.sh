#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$(uname -s)" in
  Darwin) base="$HOME/Library/Application Support"; files="Bareed.app/Contents/Resources"
    if [ -f "./requirements.txt" ]; then files="."; fi
    if [ ! -f "$files/requirements.txt" ]; then files="/Applications/Bareed.app/Contents/Resources"; fi;;
  Linux) base="${XDG_DATA_HOME:-$HOME/.local/share}"; files=".";;
esac
venv="$base/Bareed/Desktop/providers"
if [ "$(uname -s)" = Linux ]; then
  # MSAL uses the system PyGObject binding to access libsecret.
  python3.12 -m venv --system-site-packages "$venv"
else
  python3.12 -m venv "$venv"
fi
"$venv/bin/python" -m pip install -r "$files/requirements.txt"
