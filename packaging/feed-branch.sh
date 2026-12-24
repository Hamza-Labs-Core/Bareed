#!/usr/bin/env bash
# feed-branch.sh BRANCH VERSION: puts the work tree on a new BRANCH from the
# newest main, for the website update of release VERSION. Local changes to the
# website are dropped: they were made on a main that may have moved since.
# Stops, and changes nothing, if main already offers a newer version.
set -euo pipefail

# A function, because the switch may replace this file while bash reads it.
main() {
  local branch=$1 version=$2 live
  local number='^[0-9]+\.[0-9]+\.[0-9]+$'
  [[ "$version" =~ $number ]] || { echo "::error::Not a release version: '$version'"; exit 1; }
  git fetch -q origin main
  live=$(git show origin/main:website/release.json | jq -r '.body | fromjson | .version') || live=
  [[ "$live" =~ $number ]] || { echo "::error::Cannot read the version in website/release.json on main"; exit 1; }
  # The same version is fine: the release was run again.
  if [[ "$live" != "$version" && "$(printf '%s\n' "$live" "$version" | sort -V | tail -n 1)" == "$live" ]]; then
    echo "::error::The website on main already offers $live, which is newer than $version. Its feed and links stay as they are."
    exit 1
  fi
  git checkout -q -f -B "$branch" origin/main
  exit 0
}
main "$@"
