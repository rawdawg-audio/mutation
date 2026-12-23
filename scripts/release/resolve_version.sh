#!/usr/bin/env bash
# Resolves what a Release run builds: tag, version, the ref to check out, and whether it is a
# prerelease or a dry run. Fails closed on anything it does not recognise.
#
# Inputs (environment):
#   EVENT_NAME      workflow_dispatch | push
#   INPUT_BUMP      patch | minor | major        (dispatch only; default patch)
#   INPUT_DRY_RUN   true | false                 (dispatch only; default true: a dispatch
#                                                publishes only when told to)
#   REF_NAME        the pushed tag               (tag push only)
#   SHA             the commit the workflow runs on
#   GITHUB_OUTPUT   file to append `key=value` lines to (default: stdout)
#
# Rules:
#   * Dispatch: the base is the highest existing stable tag vX.Y.Z, or the version in
#     [workspace.package] of Cargo.toml when there is none. The bump is applied to it. The target
#     tag must not exist. The commit built is SHA; the tag is created only at publish time.
#   * Tag push: the tag is the version. It must be vX.Y.Z or vX.Y.Z-PRERELEASE, it must exist
#     locally, and it must point at SHA.
set -euo pipefail

out="${GITHUB_OUTPUT:-/dev/stdout}"
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
stable='^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

fail() { echo "::error::$*" >&2; exit 1; }

read_cargo_version() {
  # the version line of [workspace.package] (the first `version =` in that table)
  sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p}' Cargo.toml | head -1
}

: "${EVENT_NAME:?EVENT_NAME is required}"
: "${SHA:?SHA is required}"
[[ "$SHA" =~ ^[0-9a-f]{40}$ ]] || fail "SHA '$SHA' is not a full commit hash"
commit="$(git rev-parse -q --verify "${SHA}^{commit}" 2>/dev/null)" || fail "commit $SHA is not in this checkout"

dry_run=false
if [ "$EVENT_NAME" = "workflow_dispatch" ]; then
  case "${INPUT_DRY_RUN:-true}" in
    true) dry_run=true ;;
    false) dry_run=false ;;
    *) fail "dry_run must be true or false, not '${INPUT_DRY_RUN}'" ;;
  esac
  # Highest existing stable tag (prerelease tags are not a base).
  latest=""
  while IFS= read -r t; do
    if [[ "$t" =~ $stable ]]; then latest="$t"; break; fi
  done < <(git tag -l 'v*' --sort=-v:refname)
  if [ -n "$latest" ]; then base="${latest#v}"; else base="$(read_cargo_version)"; fi
  base="${base%%-*}"
  [[ "$base" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || fail "cannot read a base version (got '$base')"
  IFS='.' read -r major minor patch <<< "$base"
  case "${INPUT_BUMP:-patch}" in
    major) major=$((major + 1)); minor=0; patch=0 ;;
    minor) minor=$((minor + 1)); patch=0 ;;
    patch) patch=$((patch + 1)) ;;
    *) fail "unknown bump '${INPUT_BUMP}'" ;;
  esac
  version="${major}.${minor}.${patch}"
  tag="v${version}"
  if git rev-parse -q --verify "refs/tags/${tag}" >/dev/null; then
    fail "tag ${tag} already exists"
  fi
  echo "Base ${base}, bump ${INPUT_BUMP:-patch} -> ${version}; building ${commit} (dry run: ${dry_run})." >&2
  ref="$commit"
elif [ "$EVENT_NAME" = "push" ]; then
  tag="${REF_NAME:-}"
  [[ "$tag" == v* ]] || fail "'${tag}' is not a release tag"
  version="${tag#v}"
  tagged="$(git rev-parse -q --verify "refs/tags/${tag}^{commit}" 2>/dev/null)" || fail "tag ${tag} does not exist in this checkout"
  [ "$tagged" = "$commit" ] || fail "tag ${tag} points at ${tagged}, but this run is for ${commit}"
  ref="$tag"
else
  fail "unsupported event '${EVENT_NAME}' (only workflow_dispatch and tag pushes release)"
fi

# One check for both paths: a pushed tag is validated here, a computed version re-checked.
[[ "$version" =~ $semver ]] || fail "${tag} is not vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-PRERELEASE"
if [[ "$version" == *-* ]]; then prerelease=true; else prerelease=false; fi
{
  echo "tag=$tag"
  echo "version=$version"
  echo "ref=$ref"
  echo "sha=$commit"
  echo "prerelease=$prerelease"
  echo "dry_run=$dry_run"
} >> "$out"
