#!/usr/bin/env bash
# Stamps the release version into [workspace.package] of Cargo.toml in this (disposable)
# checkout and refreshes Cargo.lock for the workspace crates only. Nothing is committed.
#
#   scripts/release/stamp_version.sh <version>
#
# Fails closed: if the version does not land in Cargo.toml, or if the lockfile changes in any
# way other than the workspace crates' versions, the build must not continue (the plugins would
# report another version than the release is named after, or contain untested dependencies).
set -euo pipefail

version="${1:?usage: stamp_version.sh <version>}"
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$'
[[ "$version" =~ $semver ]] || { echo "::error::'$version' is not a semantic version" >&2; exit 1; }
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
python="$(command -v python3 || command -v python)" || { echo "::error::python is required" >&2; exit 1; }

before="$(mktemp)"
trap 'rm -f "$before"' EXIT
cp Cargo.lock "$before"

sed -i '/^\[workspace.package\]/,/^\[/{s/^version = ".*"$/version = "'"$version"'"/}' Cargo.toml
stamped="$(sed -n '/^\[workspace.package\]/,/^\[/{s/^version = "\(.*\)"$/\1/p}' Cargo.toml | head -1)"
if [ "$stamped" != "$version" ]; then
  echo "::error::version stamp failed (Cargo.toml says '$stamped', expected '$version')" >&2
  exit 1
fi

# Refresh the workspace crates' versions in Cargo.lock, and nothing else.
"${CARGO:-cargo}" update --workspace --offline || "${CARGO:-cargo}" update --workspace
"$python" "$here/verify_lock.py" "$before" Cargo.lock "$version"
echo "Stamped version $version."
