#!/usr/bin/env bash
# Tests feed-branch.sh with a repository in a temporary folder. No network.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.com GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.com

fail() { echo "FAILED: $1"; exit 1; }
write() { # folder version
  printf '{"body":"{\\"version\\":\\"%s\\"}","signature":"00"}\n' "$2" > "$1/website/release.json"
  echo "Download v$2" > "$1/website/index.html"
}
publish() { # version: a feed that reaches main from elsewhere
  write "$dir/other" "$1"
  git -C "$dir/other" commit -q -a -m "Publish $1"
  git -C "$dir/other" push -q origin main
}
# The release job took main at one version and wrote its own version into the
# website. Then main moved on.
prepare() { # version-at-checkout own-version version-on-main
  rm -rf "$dir/origin" "$dir/other" "$dir/job"
  git init -q --bare -b main "$dir/origin"
  git init -q -b main "$dir/other"
  git -C "$dir/other" remote add origin "$dir/origin"
  mkdir "$dir/other/website"
  write "$dir/other" "$1"
  git -C "$dir/other" add website
  git -C "$dir/other" commit -q -m "Publish $1"
  git -C "$dir/other" push -q origin main
  git clone -q "$dir/origin" "$dir/job"
  write "$dir/job" "$2"
  if [[ "$3" != "$1" ]]; then publish "$3"; fi
}
run() { (cd "$dir/job" && bash "$here/feed-branch.sh" "$@"); }
switches() { # version what
  run "release/v$1-feed" "$1" > "$dir/said" 2>&1 || fail "$2: $(sed 's/^:://' "$dir/said")"
  [[ "$(git -C "$dir/job" branch --show-current)" == "release/v$1-feed" ]] || fail "$2: wrong branch"
  [[ "$(git -C "$dir/job" rev-parse HEAD)" == "$(git -C "$dir/origin" rev-parse main)" ]] || fail "$2: not the newest main"
  [[ -z "$(git -C "$dir/job" status --porcelain)" ]] || fail "$2: the work tree is not clean"
  echo "ok: $2"
}
# The reason counts too, or any mistake would pass for a refusal. It is kept out
# of the log, where it would look like an error.
stops() { # reason version what
  local before after
  before=$(git -C "$dir/job" branch --show-current; cat "$dir/job/website/release.json")
  if run "release/v$2-feed" "$2" > "$dir/said" 2>&1; then fail "$3: it did not stop"; fi
  grep -qF -- "$1" "$dir/said" || fail "$3: $(sed 's/^:://' "$dir/said")"
  after=$(git -C "$dir/job" branch --show-current; cat "$dir/job/website/release.json")
  [[ "$before" == "$after" ]] || fail "$3: something was changed"
  echo "ok: $3"
}

prepare 1.2.1 1.2.3 1.2.2
git -C "$dir/job" fetch -q origin main
if git -C "$dir/job" checkout -q -B plain origin/main 2> /dev/null; then fail "a plain switch works, so this tests nothing"; fi
switches 1.2.3 "main got the feed before this one while the release ran"

prepare 1.2.2 1.2.3 1.2.2
switches 1.2.3 "main did not move"

prepare 1.2.3 1.2.3 1.2.3
switches 1.2.3 "a release run again"

prepare 1.2.99 1.2.100 1.2.99
switches 1.2.100 "1.2.100 is newer than 1.2.99"

prepare 1.2.2 1.2.3 1.2.4
stops "already offers 1.2.4, which is newer than 1.2.3" 1.2.3 "a newer feed that came in between stays"

prepare 1.2.100 1.2.99 1.2.100
stops "already offers 1.2.100, which is newer than 1.2.99" 1.2.99 "an older release run again changes nothing"

prepare 1.2.2 1.2.3 broken
stops "Cannot read the version" 1.2.3 "an unreadable feed on main"

prepare 1.2.2 1.2.3 1.2.2
stops "Not a release version" v1.2.3 "a tag in place of a version"
