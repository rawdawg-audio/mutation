#!/usr/bin/env bash
# Writes the header of the release notes to stdout.
#
#   scripts/release/notes.sh <version> <tag> <owner/repo>
set -euo pipefail
version="${1:?usage: notes.sh <version> <tag> <owner/repo>}"
tag="${2:?usage: notes.sh <version> <tag> <owner/repo>}"
repo="${3:?usage: notes.sh <version> <tag> <owner/repo>}"
cat <<NOTES
**Mutation ${version}**: an experimental spectral transformation effect, as CLAP and VST3.

> Packages are **unsigned**. Release gates that need real audio hardware, manual
> listening or independent hosts are tracked as open in
> [PROGRESS.md](https://github.com/${repo}/blob/${tag}/PROGRESS.md).

| Platform | File |
|---|---|
| Ubuntu (x86-64) | \`mutation-${version}-linux-x86_64.tar.gz\` |
| Windows (x64) | \`mutation-${version}-windows-x86_64.zip\` |

Each archive holds \`Mutation.clap\`, the \`Mutation.vst3\` bundle, the licence,
the third-party notices and \`INSTALL.txt\`. No administrator rights are needed:

| | CLAP | VST3 |
|---|---|---|
| Ubuntu | \`~/.clap/\` | \`~/.vst3/\` |
| Windows | \`%LOCALAPPDATA%\\Programs\\Common\\CLAP\\\` | \`%LOCALAPPDATA%\\Programs\\Common\\VST3\\\` |

Copy the two items there, rescan plugins in your host and insert Mutation as an effect on a
track or bus that carries audio. It reports a fixed latency of 2048 samples, which hosts
compensate. Verify the downloads with \`sha256sum -c SHA256SUMS.txt\`. See the
[user guide](https://github.com/${repo}/blob/${tag}/docs/USER_GUIDE.md).
NOTES
