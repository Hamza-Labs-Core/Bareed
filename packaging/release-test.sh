#!/usr/bin/env bash
# Tests release.sh with a stand-in for gh. No network and no token.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir "$dir/bin"
cat > "$dir/bin/gh" <<'GH'
#!/usr/bin/env bash
# Answers from $FAKE/releases.json and the files in $FAKE/files.
set -euo pipefail
if [[ "$1" == api && "$2" == --method ]]; then
  [[ "$3" == DELETE ]]
  echo "${4##*/}" >> "$FAKE/deleted"
elif [[ "$1" == api && "$2" == --paginate ]]; then
  [[ ! -e "$FAKE/down" ]] || exit 1
  jq -r "${@: -1}" "$FAKE/releases.json"
elif [[ "$1" == api ]]; then
  one=$FAKE/releases.json
  [[ ! -e "$FAKE/later.json" ]] || one=$FAKE/later.json
  jq --argjson id "${2##*/}" '.[] | select(.id == $id)' "$one" | jq -r "${@: -1}"
elif [[ "$1 $2" == "release download" ]]; then
  [[ "$4 $6" == "--dir --pattern" ]]
  [[ -e "$FAKE/files/$7" ]] || { echo "no assets match" >&2; exit 1; }
  mkdir -p "$5"
  cp "$FAKE/files/$7" "$5/"
else
  echo "Unexpected: gh $*" >&2
  exit 1
fi
GH
chmod +x "$dir/bin/gh"
export PATH="$dir/bin:$PATH" FAKE="$dir/fake" GH_REPO=owner/app TAG=v1.2.3 VERSION=1.2.3

reset() { rm -rf "$FAKE" "$dir/out" "$dir/to"; mkdir -p "$FAKE/files"; echo "[$1]" > "$FAKE/releases.json"; }
release() { # id draft tag author file
  printf '{"id":%s,"draft":%s,"tag_name":"%s","author":{"login":"%s"},"assets":[{"name":"%s"}]}' "$1" "$2" "$3" "${4:-github-actions[bot]}" "${5:-SHA256SUMS.txt}"
}
run() { bash "$here/release.sh" "$@"; }
is() { # expected what command...
  local expected=$1 what=$2 got
  shift 2
  got=$(run "$@") || { echo "FAILED: $what: it stopped"; exit 1; }
  [[ "$got" == "$expected" ]] || { echo "FAILED: $what: '$got'"; exit 1; }
  echo "ok: $what"
}
# The reason counts too, or any mistake would pass for a refusal. It is kept out
# of the log, where it would look like an error.
stops() { # reason what command...
  local reason=$1 what=$2
  shift 2
  if run "$@" > "$dir/said" 2>&1; then echo "FAILED: $what: it did not stop"; exit 1; fi
  grep -qF -- "$reason" "$dir/said" || { echo "FAILED: $what: $(sed 's/^:://' "$dir/said")"; exit 1; }
  echo "ok: $what"
}
kept() { [[ ! -e "$FAKE/deleted" ]] || { echo "FAILED: something was deleted"; exit 1; }; }

reset ""
is none "no release" state
is "" "nothing to delete" clear
kept
reset "$(release 1 false v1.2.2),$(release 2 true v1.2.30),$(release 3 true v1.2.4)"
is none "releases and drafts of other tags do not count" state
is "" "and are not deleted" clear
kept

reset "$(release 1 false v1.2.2),$(release 7 true v1.2.3 '' Setup.exe)"
is draft "a draft is not published" state
stops "is not published" "its files are not used" fetch "$dir/out"
kept
is "Deleted the draft of v1.2.3 that a cancelled run left" "it is deleted" clear
[[ "$(cat "$FAKE/deleted")" == 7 ]] || { echo "FAILED: deleted $(cat "$FAKE/deleted")"; exit 1; }
echo "ok: and only that one"

reset "$(release 7 true v1.2.3)"
release 7 false v1.2.3 | sed 's/.*/[&]/' > "$FAKE/later.json"
stops "is no draft of v1.2.3" "one that was published just now is not deleted" clear
kept
reset "$(release 7 true v1.2.3 someone)"
stops "not from a release run" "a draft that a person made is not deleted" clear
kept
reset "$(release 7 true v1.2.3),$(release 8 true v1.2.3)"
stops "Several drafts" "several drafts are left alone" clear
kept
reset ""
touch "$FAKE/down"
stops "Could not list" "no answer is not the same as no release" state
TAG=main stops "is not the tag" "only a version tag" state

platforms() { # folder
  mkdir -p "$1"/{windows-x64,linux-x64,macos-arm64}
  echo w > "$1/windows-x64/BareedSetup-1.2.3-windows-x64.exe"
  for p in linux-x64 macos-arm64; do echo "$p" > "$1/$p/BareedSetup-1.2.3-$p"; echo "$p t" > "$1/$p/BareedSetup-1.2.3-$p.tar.gz"; done
}
reset "$(release 7 false v1.2.3),$(release 8 true v1.2.3)"
platforms "$dir/new"
cp "$dir"/new/*/* "$FAKE/files/"
(cd "$FAKE/files" && LC_ALL=C && sha256sum -b BareedSetup-* > SHA256SUMS.txt)
is published "a published release" state
stops "published in the meantime" "is never deleted" clear
kept
is "" "its files are used" fetch "$dir/out"
diff -r "$dir/new" "$dir/out"
is "" "and are the five" take "$dir/out" "$dir/to"
[[ $(ls "$dir/to" | wc -l) == 5 ]] || { echo "FAILED: $(ls "$dir/to")"; exit 1; }
echo x >> "$FAKE/files/BareedSetup-1.2.3-linux-x64"
stops "do not match" "a file that is not the one in SHA256SUMS.txt" fetch "$dir/out"
rm "$FAKE/files/BareedSetup-1.2.3-linux-x64"
stops "no assets match" "a missing file" fetch "$dir/out"
reset "$(release 7 false v1.2.3 '' Setup.exe)"
stops "has no SHA256SUMS.txt" "a published release without checksums" state

platforms "$dir/extra"
touch "$dir/extra/linux-x64/picture.png"
stops "Not the files of linux-x64" "another file" take "$dir/extra" "$dir/to"
platforms "$dir/less"
rm "$dir/less/macos-arm64/BareedSetup-1.2.3-macos-arm64"
stops "Not the files of macos-arm64" "one file less" take "$dir/less" "$dir/to"
platforms "$dir/more"
mkdir "$dir/more/pictures"
stops "Not the three platforms" "another folder" take "$dir/more" "$dir/to"

# files-hash.py, which compares the files of two jobs.
platforms "$dir/a"
python=$(command -v python3 || command -v python)
hash=$("$python" -I "$here/files-hash.py" "$dir/a" 2>/dev/null)
platforms "$dir/b"
"$python" -I "$here/files-hash.py" "$dir/b" '**/*' "$hash" > /dev/null 2>&1 || { echo "FAILED: the same files"; exit 1; }
echo "ok: the same files have the same hash"
for change in "echo x >> '$dir/b/windows-x64/BareedSetup-1.2.3-windows-x64.exe'" "touch '$dir/b/new'" "mv '$dir/b/linux-x64' '$dir/b/linux'"; do
  rm -rf "$dir/b"
  platforms "$dir/b"
  eval "$change"
  if "$python" -I "$here/files-hash.py" "$dir/b" '**/*' "$hash" > /dev/null 2>&1; then echo "FAILED: $change was not seen"; exit 1; fi
done
echo "ok: other content, one file more and another name are seen"
echo "All release tests passed"
