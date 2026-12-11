#!/usr/bin/env bash
# Every link into a GLODI-Engineering repository names a ref that repository has.
#
# The project's repositories do not share a default branch: some are `main`, some `master`. A link
# written as `.../gsim-core/blob/main/...` looks right and is a 404, and nothing turns red. Three
# such links sat in this repository's dev guide until the documentation audit of 2026-12-11.
#
# This reads every tracked text file, finds each
# `github.com/GLODI-Engineering/<repo>/(blob|tree)/<ref>/` and fails when `<ref>` is not that
# repository's default branch. A commit SHA (7 to 40 hex digits) and a version tag (`v1.2.3`) are
# accepted too: they are deliberate pins, not branch names. It runs offline, against the map
# below, so it is as fast as grep and never flakes; the price is that the map must be kept true,
# so a link to a repository the map does not list fails as well, and asks for a line.
#
# Written to be copied into any of the project's repositories unchanged: it reads only
# `git ls-files` and needs bash, git, grep and sed.
set -euo pipefail

cd "$(dirname "$0")/.."

# The default branch of each public GLODI-Engineering repository, as GitHub reports it
# (`gh api repos/GLODI-Engineering/<repo> --jq .default_branch`). Add a line when a link to a
# new repository fails; correct one if a repository renames its default branch.
declare -A default_branch=(
  [general-mna]=main
  [general-simulator]=main
  [gs-ui-probe]=main
  [gs-waveform-measurements]=master
  [gsim-core]=master
  [gsim-tools]=master
  [omni-schematics]=main
  [spice-lsp]=master
)

fail=0
checked=0
mapfile -t tracked < <(git ls-files)

for file in "${tracked[@]}"; do
  [ -f "$file" ] || continue
  grep -Iq . "$file" 2>/dev/null || continue
  # file:line:url, one per link.
  while IFS= read -r hit; do
    lineno="${hit%%:*}"
    url="${hit#*:}"
    repo=$(printf '%s' "$url" | sed -E 's#^github\.com/GLODI-Engineering/([^/]+)/(blob|tree)/([^/]+)/?.*#\1#')
    ref=$(printf '%s' "$url" | sed -E 's#^github\.com/GLODI-Engineering/([^/]+)/(blob|tree)/([^/]+)/?.*#\3#')
    checked=$((checked + 1))
    want="${default_branch[$repo]:-}"
    if [ -z "$want" ]; then
      printf '%s:%s: links to GLODI-Engineering/%s, which this check has no default branch for; add it to the map in %s\n' \
        "$file" "$lineno" "$repo" "$0" >&2
      fail=1
    elif [ "$ref" = "$want" ]; then
      :
    elif printf '%s' "$ref" | grep -Eq '^([0-9a-f]{7,40}|v[0-9]+(\.[0-9]+)*)$'; then
      :
    else
      printf '%s:%s: GLODI-Engineering/%s/…/%s: that repository'\''s default branch is %s\n' \
        "$file" "$lineno" "$repo" "$ref" "$want" >&2
      fail=1
    fi
  done < <(grep -noE 'github\.com/GLODI-Engineering/[A-Za-z0-9._-]+/(blob|tree)/[A-Za-z0-9._-]+' "$file" || true)
done

if [ "$checked" -eq 0 ]; then
  echo "✗ no github.com/GLODI-Engineering/<repo>/(blob|tree)/<ref> link found: either none exist, or this check no longer reads them" >&2
  exit 1
fi
if [ "$fail" -ne 0 ]; then
  echo "✗ a link names a branch its repository does not have (a 404)" >&2
  exit 1
fi
echo "GLODI links: $checked checked, each names its repository's default branch or a pin"
