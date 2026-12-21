#!/usr/bin/env bash
# SEC-10 guard: embedded browser engines (wry, WebView, webkit, mshtml) may
# appear only in src/proton_prompt.rs (the isolated Proton human-verification
# prompt). Mail rendering must never pull in a browser engine.
set -euo pipefail

ROOT="${1:-src}"

# Strip single-line comments (//...) and CSS -webkit-* vendor prefixes, then
# flag any remaining reference to wry, WebView, webkit, or mshtml outside
# src/proton_prompt.rs (and the two test files that assert notices / viewer
# crate dependency lists).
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
        if (line ~ /\<(wry|WebView|WebView2|webkit|webkit2gtk|WKWebView|mshtml)\>/ || tolower(line) ~ /\<(webview|webkit|mshtml)\>/) {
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
