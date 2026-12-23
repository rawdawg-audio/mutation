#!/usr/bin/env bash
# Archives a built package and tests the archive the way a user receives it: unpack it into a
# fresh directory, check that it holds exactly the payload with matching checksums, load both
# plugin binaries through their real entry points and compare their audio with the engine.
#
#   scripts/release/archive.sh <version> <linux|windows>
#
# Needs dist/mutation-<version>-<platform>-x86_64 (from `cargo xtask package`).
# Writes target/release-archives/<package>.tar.gz (Linux) or .zip (Windows).
set -euo pipefail

version="${1:?usage: archive.sh <version> <linux|windows>}"
platform="${2:?usage: archive.sh <version> <linux|windows>}"
package="mutation-${version}-${platform}-x86_64"
fail() { echo "::error::$*" >&2; exit 1; }

test -d "dist/$package" || { ls -la dist 2>/dev/null || true; fail "dist/$package was not produced"; }
mkdir -p target/release-archives
rm -rf target/release-smoke && mkdir -p target/release-smoke
case "$platform" in
  linux)
    archive="target/release-archives/$package.tar.gz"
    tar -C dist -czf "$archive" "$package"
    tar -C target/release-smoke -xzf "$archive"
    ;;
  windows)
    archive="target/release-archives/$package.zip"
    rm -f "$archive"
    (cd dist && 7z a -tzip "../$archive" "$package" > /dev/null)
    7z x "$archive" -otarget/release-smoke -y > /dev/null
    ;;
  *) fail "unknown platform '$platform'" ;;
esac
ls -l target/release-archives

# What a user downloads is what gets tested. `abi-smoke --package` refuses a package with a
# missing, extra or altered file, a wrong directory name or a wrong reported version.
pkg="target/release-smoke/$package"
test -d "$pkg" || fail "the archive does not contain $package/"
for f in Mutation.clap Mutation.vst3 LICENSE THIRD-PARTY-NOTICES.md INSTALL.txt SHA256SUMS; do
  test -e "$pkg/$f" || fail "$f is missing from the archive"
done
(cd "$pkg" && sha256sum -c SHA256SUMS)
"${CARGO:-cargo}" xtask abi-smoke --package "$pkg" --expect-version "$version"
echo "Archive $archive passed its smoke test."
