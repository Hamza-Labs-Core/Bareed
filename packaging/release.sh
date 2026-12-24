#!/usr/bin/env bash
# The files of a GitHub release. Tested by release-test.sh. Needs GH_REPO, TAG,
# VERSION and, to see drafts, a GH_TOKEN that may write.
#
#   release.sh state        say none, draft or published for TAG
#   release.sh fetch DIR    get the files of the published release into DIR/<platform>
#   release.sh take DIR TO  move exactly the five files of DIR/<platform> into TO
#   release.sh clear        delete the draft that a cancelled run left for TAG
set -euo pipefail
platforms=(windows-x64 linux-x64 macos-arm64)
stop() { echo "::error::$*" >&2; exit 1; }

names() {
  case $1 in
    windows-x64) echo "BareedSetup-$VERSION-$1.exe" ;;
    *) printf '%s\n' "BareedSetup-$VERSION-$1" "BareedSetup-$VERSION-$1.tar.gz" ;;
  esac
}

# "id draft has-sums author" for each release of exactly this tag. gh makes a
# release as a draft, uploads the files and then publishes it.
releases() {
  local all id draft sums author tag
  all=$(gh api --paginate "repos/$GH_REPO/releases?per_page=100" --jq \
    '.[] | "\(.id) \(.draft) \([.assets[].name] | any(. == "SHA256SUMS.txt")) \(.author.login) \(.tag_name)"') || stop "Could not list the releases"
  while read -r id draft sums author tag; do
    if [[ "$tag" == "$TAG" ]]; then echo "$id $draft $sums $author"; fi
  done <<< "$all"
}

# Sets id and state.
look() {
  local rows published drafts sums author
  rows=$(releases)
  published=$(awk '$2 == "false"' <<< "$rows")
  drafts=$(awk '$2 == "true"' <<< "$rows")
  id='' state=none
  if [[ -n "$published" ]]; then
    [[ $(wc -l <<< "$published") == 1 ]] || stop "Several releases of $TAG are published"
    read -r id _ sums _ <<< "$published"
    [[ "$sums" == true ]] || stop "The published release $TAG has no SHA256SUMS.txt"
    state=published
  elif [[ -n "$drafts" ]]; then
    [[ $(wc -l <<< "$drafts") == 1 ]] || stop "Several drafts of $TAG: delete them by hand"
    read -r id _ _ author <<< "$drafts"
    [[ "$author" == 'github-actions[bot]' ]] || stop "The draft of $TAG is not from a release run: publish or delete it by hand"
    state=draft
  fi
}

fetch() {
  local platform name
  look
  [[ "$state" == published ]] || stop "$TAG is not published"
  rm -rf "$1"
  mkdir -p "$1"
  for platform in "${platforms[@]}"; do
    for name in $(names "$platform"); do
      gh release download "$TAG" --dir "$1/$platform" --pattern "$name"
    done
  done
  gh release download "$TAG" --dir "$1/sums" --pattern SHA256SUMS.txt
  for platform in "${platforms[@]}"; do (cd "$1/$platform" && sha256sum -b -- *); done | LC_ALL=C sort -k2 > "$1/sums/found"
  cmp "$1/sums/found" "$1/sums/SHA256SUMS.txt" || stop "The files of $TAG do not match its SHA256SUMS.txt"
  rm -r "$1/sums"
}

take() {
  local platform found expected
  found=$(ls -A "$1" | LC_ALL=C sort)
  expected=$(printf '%s\n' "${platforms[@]}" | LC_ALL=C sort)
  [[ "$found" == "$expected" ]] || stop "Not the three platforms: $found"
  mkdir -p "$2"
  for platform in "${platforms[@]}"; do
    expected=$(names "$platform" | sed 's/^/f /' | LC_ALL=C sort)
    found=$(find "$1/$platform" -mindepth 1 -printf '%y %P\n' | LC_ALL=C sort)
    [[ "$found" == "$expected" ]] || stop "Not the files of $platform: $found"
    mv "$1/$platform"/* "$2/"
  done
}

clear_draft() {
  local now
  look
  case $state in
    none) return ;;
    published) stop "$TAG has been published in the meantime" ;;
  esac
  # Once more, for this one: it must still be a draft, and of this tag.
  now=$(gh api "repos/$GH_REPO/releases/$id" --jq '"\(.draft) \(.tag_name)"') || stop "Could not read the draft of $TAG"
  [[ "$now" == "true $TAG" ]] || stop "Release $id is no draft of $TAG: $now"
  gh api --method DELETE "repos/$GH_REPO/releases/$id" || stop "Could not delete the draft of $TAG"
  echo "Deleted the draft of $TAG that a cancelled run left"
}

[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ && "$TAG" == "v$VERSION" || "$1" == take ]] || stop "$TAG is not the tag of version $VERSION"
case $1 in
  state) look; echo "$state" ;;
  fetch) fetch "$2" ;;
  take) take "$2" "$3" ;;
  clear) clear_draft ;;
  *) stop "Unknown command $1" ;;
esac
