#!/usr/bin/env bash
# Runs the whole test suite as Windows executables from WSL.
#
# Every test target of the workspace is cross-built for x86_64-pc-windows-gnu and
# each resulting .exe is started on Windows through WSL interop, with
# MUT_REQUIRE_DISPLAY set so that a test which cannot open its window fails
# instead of printing NOT RUN. The list of executables comes from cargo, and
# the run ends with the same inventory check CI makes
# (scripts/check_test_inventory.py): a target that did not build, did not run
# or ran no tests fails the script.
#
# This is a MinGW build running on the developer's Windows. It is not the MSVC
# build that CI makes and releases ship; say so wherever the result is quoted.
#
# Needs: the x86_64-pc-windows-gnu Rust target, a MinGW-w64 linker, WSL interop.
set -euo pipefail

cd "$(dirname "$0")/.."
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER:-x86_64-w64-mingw32-gcc}"

built="$(mktemp)"
log="$(mktemp)"
trap 'rm -f "$built" "$log"' EXIT

# The build's exit status is checked here, not lost in a pipe: one target that
# does not compile must not leave a smaller suite that passes.
if ! cargo test --workspace --locked --target x86_64-pc-windows-gnu --no-run --message-format=json > "$built"; then
  echo "the Windows test build failed" >&2
  exit 1
fi

# One line per test executable: the label cargo prints when it runs it
# ("tests/x.rs" or "unittests src/lib.rs"), a tab, the executable.
mapfile -t executables < <(
  python3 -c '
import json, os, sys
for line in open(sys.argv[1], encoding="utf-8"):
    try:
        message = json.loads(line)
    except ValueError:
        continue
    if message.get("reason") != "compiler-artifact" or not message.get("profile", {}).get("test") or not message.get("executable"):
        continue
    target = message["target"]
    source = os.path.relpath(target["src_path"], os.path.dirname(message["manifest_path"])).replace(os.sep, "/")
    label = source if "test" in target["kind"] else "unittests " + source
    print(label + "\t" + message["executable"])
' "$built"
)
if [ "${#executables[@]}" -eq 0 ]; then
  echo "no test executables were built" >&2
  exit 1
fi

export MUT_REQUIRE_DISPLAY=1
export WSLENV="${WSLENV:+$WSLENV:}MUT_REQUIRE_DISPLAY/w"
failed=0
for entry in "${executables[@]}"; do
  label="${entry%%$'\t'*}"
  exe="${entry#*$'\t'}"
  name="$(basename "$exe")"
  echo "     Running $label ($exe)" | tee -a "$log"
  # The ABI and embedding tests load the plugin library that sits next to them.
  set +e
  (cd "$(dirname "$exe")" && "./$name") 2>&1 | tee -a "$log"
  status="${PIPESTATUS[0]}"
  set -e
  if [ "$status" -ne 0 ]; then
    echo "FAILED: $name (exit $status)"
    failed=$((failed + 1))
  fi
done
echo "${#executables[@]} Windows test executables run, $failed failed"
if ! python3 scripts/check_test_inventory.py "$log"; then
  failed=$((failed + 1))
fi
[ "$failed" -eq 0 ]
