#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$(uname -s)" in
  Darwin) base="$HOME/Library/Application Support"; files="Bareed.app/Contents/Resources";;
  Linux) base="${XDG_DATA_HOME:-$HOME/.local/share}"; files=".";;
esac
venv="$base/Bareed/Desktop/providers"
python3.12 -m venv "$venv"
"$venv/bin/python" -m pip install -r "$files/requirements.txt"
