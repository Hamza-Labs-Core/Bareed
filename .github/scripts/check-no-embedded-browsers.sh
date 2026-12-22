#!/usr/bin/env bash
# SEC-10 guard: embedded browser engines (wry, WebView, webkit, mshtml) may
# appear only in src/proton_prompt.rs (the isolated Proton human-verification
# prompt). Mail rendering must never pull in a browser engine.
#
# Uses strictly portable POSIX ERE character classes (no GNU-only word
# boundary anchors) so mawk (Ubuntu's default awk), gawk, and BSD awk all
# behave identically.
set -euo pipefail

ROOT="${1:-src}"

hits=$(
  find "$ROOT" -type f -name '*.rs' | sort | while IFS= read -r file; do
    norm="${file#./}"
    case "$norm" in
      src/proton_prompt.rs|*/proton_prompt.rs) continue ;;
      src/tests.rs|src/viewers/tests.rs) continue ;;
    esac
    awk '
      {
        line = $0
        sub(/\/\/.*/, "", line)
        gsub(/-webkit-[A-Za-z0-9-]+/, "", line)
        lower = tolower(line)
        if (lower ~ /(^|[^a-z0-9_])(wry|webview|webview2|webkit|webkit2gtk|wkwebview|mshtml)($|[^a-z0-9_])/) {
          printf "%s:%d:%s\n", FILENAME, FNR, $0
        }
      }
    ' "$file"
  done
)

if [ -n "$hits" ]; then
  echo "ERROR: embedded browser reference found outside src/proton_prompt.rs:" >&2
  echo "$hits" >&2
  exit 1
fi

echo "OK: no embedded browser references outside src/proton_prompt.rs"
