#!/usr/bin/env python3
"""Decides whether a commit may be released: its newest CI run on a push must be complete and green.

    gh run list --workflow ci.yml --commit <sha> --json databaseId,headSha,status,conclusion,createdAt,event \
        | python3 scripts/release/check_ci.py --sha <sha>

Exit 0 only if at least one run of the workflow that was started by a push exists for exactly
that commit and the newest of them finished with conclusion "success". A missing run, a run
for another commit, a newest run that failed, was cancelled or is still in progress: all exit
1. Malformed input exits 1.

Only `push` runs count. A `pull_request` run is recorded under the head commit of the branch
but tests the merge of that branch with its base: a different tree from the one a tag on that
commit would release.
"""
import json
import sys


def decide(runs, sha):
    """Returns (ok, message)."""
    if not isinstance(runs, list):
        return False, "the CI run list is not a list"
    for_commit = [r for r in runs if isinstance(r, dict) and r.get("headSha") == sha]
    mine = [r for r in for_commit if r.get("event") == "push"]
    if not mine:
        if for_commit:
            events = sorted({str(r.get("event")) for r in for_commit})
            return False, f"no CI run on a push for {sha} (only: {', '.join(events)}); a pull-request run tests another tree"
        others = sorted({str(r.get("headSha"))[:12] for r in runs if isinstance(r, dict)})
        seen = f" (runs exist for other commits: {', '.join(others)})" if others else ""
        return False, f"no CI run for {sha}{seen}"
    # Newest first: createdAt is ISO 8601 UTC, so it sorts as text; the run ID breaks ties.
    mine.sort(key=lambda r: (str(r.get("createdAt", "")), int(r.get("databaseId", 0) or 0)), reverse=True)
    newest = mine[0]
    status, conclusion = newest.get("status"), newest.get("conclusion")
    run = newest.get("databaseId", "?")
    if status != "completed":
        return False, f"the newest CI run for {sha} (run {run}) is not finished (status {status!r})"
    if conclusion != "success":
        return False, f"the newest CI run for {sha} (run {run}) did not succeed (conclusion {conclusion!r})"
    return True, f"CI passed for {sha} (run {run})"


def main(argv):
    if len(argv) != 3 or argv[1] != "--sha" or len(argv[2]) != 40 or any(c not in "0123456789abcdef" for c in argv[2]):
        print("usage: check_ci.py --sha <40-hex commit>  (run list as JSON on stdin)", file=sys.stderr)
        return 2
    try:
        runs = json.load(sys.stdin.buffer)  # bytes: JSON is UTF-8 whatever the locale says
    except (json.JSONDecodeError, UnicodeDecodeError) as e:
        print(f"::error::cannot read the CI run list: {e}")
        return 1
    ok, message = decide(runs, argv[2])
    print(message if ok else f"::error::{message}. Push the commit (or wait for its CI run) and release once CI is green.")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
