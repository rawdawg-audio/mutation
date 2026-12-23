#!/usr/bin/env python3
"""Tests of the release logic in scripts/release/, of the CI gates in scripts/ and of the workflows.

    python3 scripts/test_release_scripts.py            # the script logic and the payload check
    python3 scripts/test_release_scripts.py --package  # also: the real package with wrong expectations
    python3 scripts/test_release_scripts.py --package --package-root DIR   # the package is in DIR, not in dist/

Each test runs the real script the workflows run, in a throw-away git repository or on real
files, and checks both that the good case passes and that each bad case fails closed: a wrong
version, a wrong commit, a failed, unfinished or missing CI run, an altered dependency graph, a
missing, extra or altered payload file, a corrupted checksum, a test target that did not run,
and a locale that is not UTF-8. Nothing here touches the network, a remote, or this
repository's tags. Two tests call cargo (`cargo metadata`, and the `xtask` tool for the payload
check); none builds or loads a plugin unless `--package` is given.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.dont_write_bytecode = True  # importing the scripts below must not leave __pycache__ in the tree

ROOT = Path(__file__).resolve().parent.parent
REL = ROOT / "scripts" / "release"
sys.path.insert(0, str(REL))
sys.path.insert(0, str(ROOT / "scripts"))
import check_ci  # noqa: E402
import check_pins  # noqa: E402
import check_test_inventory  # noqa: E402
import scrub_evidence  # noqa: E402
import verify_lock  # noqa: E402

BASH = shutil.which("bash")


def git(cwd, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.invalid", GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.invalid")
    return subprocess.run(["git", "-c", "init.defaultBranch=main", "-c", "tag.gpgSign=false", "-c", "commit.gpgSign=false", *args], cwd=cwd, env=env, capture_output=True, encoding="utf-8", errors="replace", check=True).stdout.strip()


class Repo:
    """A throw-away repository with a Cargo.toml like this workspace's."""

    def __init__(self, version="0.1.0"):
        self.dir = Path(tempfile.mkdtemp(prefix="mut-release-test-"))
        (self.dir / "Cargo.toml").write_text(
            '[workspace]\nmembers = []\n\n[workspace.package]\nversion = "%s"\nedition = "2021"\n\n[workspace.dependencies]\nserde = { version = "=1.0.230" }\n' % version
        , encoding="utf-8")
        git(self.dir, "init", "-q")
        git(self.dir, "add", "-A")
        git(self.dir, "commit", "-q", "-m", "one")
        self.sha = git(self.dir, "rev-parse", "HEAD")

    def commit(self, text="x"):
        (self.dir / "file").write_text(text, encoding="utf-8")
        git(self.dir, "add", "-A")
        git(self.dir, "commit", "-q", "-m", text)
        return git(self.dir, "rev-parse", "HEAD")

    def tag(self, name, annotated=False, at=None):
        args = ["tag"] + (["-a", "-m", name] if annotated else []) + [name] + ([at] if at else [])
        git(self.dir, *args)

    def resolve(self, **env):
        out = self.dir / "out.txt"
        if out.exists():
            out.unlink()
        full = dict(os.environ, GITHUB_OUTPUT=str(out))
        for k in ("EVENT_NAME", "INPUT_BUMP", "INPUT_DRY_RUN", "REF_NAME", "SHA"):
            full.pop(k, None)
        full.update(env)
        p = subprocess.run([BASH, str(REL / "resolve_version.sh")], cwd=self.dir, env=full, capture_output=True, encoding="utf-8", errors="replace")
        values = dict(line.split("=", 1) for line in out.read_text(encoding="utf-8").splitlines()) if out.exists() else {}
        return p.returncode, values, p.stderr

    def close(self):
        shutil.rmtree(self.dir, ignore_errors=True)


class ResolveVersion(unittest.TestCase):
    def setUp(self):
        self.repo = Repo()
        self.addCleanup(self.repo.close)

    def dispatch(self, bump="patch", dry="false", sha=None):
        return self.repo.resolve(EVENT_NAME="workflow_dispatch", INPUT_BUMP=bump, INPUT_DRY_RUN=dry, SHA=sha or self.repo.sha)

    def test_first_dispatch_bumps_the_cargo_version(self):
        code, v, err = self.dispatch()
        self.assertEqual(code, 0, err)
        self.assertEqual(v, {"tag": "v0.1.1", "version": "0.1.1", "ref": self.repo.sha, "sha": self.repo.sha, "prerelease": "false", "dry_run": "false"})
        self.assertEqual(self.dispatch("minor")[1]["version"], "0.2.0")
        self.assertEqual(self.dispatch("major")[1]["version"], "1.0.0")
        self.assertEqual(git(self.repo.dir, "tag", "-l"), "", "resolving creates no tag")

    def test_dispatch_bumps_from_the_highest_stable_tag(self):
        for t in ("v0.1.0", "v0.9.0", "v0.10.2", "v0.10.3-rc.1", "v1.0.0-beta.2", "vnext", "v2", "v0.10.2.1"):
            self.repo.tag(t)
        self.assertEqual(self.dispatch("patch")[1]["version"], "0.10.3", "0.10.2 is the highest stable tag (not 0.9.0, not a prerelease)")
        self.assertEqual(self.dispatch("minor")[1]["version"], "0.11.0")
        self.assertEqual(self.dispatch("major")[1]["version"], "1.0.0")

    def test_dry_run_is_reported_and_validated(self):
        code, v, _ = self.dispatch(dry="true")
        self.assertEqual((code, v["dry_run"]), (0, "true"))
        self.assertNotEqual(self.dispatch(dry="yes")[0], 0)
        self.assertNotEqual(self.dispatch(dry="TRUE")[0], 0, "only the two exact words")

    def test_a_dispatch_is_a_dry_run_unless_told_otherwise(self):
        # A dispatch that does not say (the input missing or empty) must not publish.
        for env in ({}, {"INPUT_DRY_RUN": ""}):
            code, v, err = self.repo.resolve(EVENT_NAME="workflow_dispatch", INPUT_BUMP="patch", SHA=self.repo.sha, **env)
            self.assertEqual((code, v.get("dry_run")), (0, "true"), err)
        code, v, _ = self.dispatch(dry="false")
        self.assertEqual((code, v["dry_run"]), (0, "false"), "publishing is asked for in so many words")
        # A pushed tag is the owner's explicit release: never a dry run, whatever the inputs say.
        self.repo.tag("v0.1.0")
        code, v, _ = self.repo.resolve(EVENT_NAME="push", REF_NAME="v0.1.0", SHA=self.repo.sha, INPUT_DRY_RUN="true")
        self.assertEqual((code, v["dry_run"]), (0, "false"))

    def test_an_existing_target_tag_is_refused(self):
        # The target is always above the highest stable tag, so it can only already exist if a
        # tag appeared after the tags were listed (a concurrent release). Simulate exactly that:
        # the listing sees no tags, the existence check does.
        r = Repo("0.5.0")
        self.addCleanup(r.close)
        r.tag("v0.5.1")
        shim = r.dir / "shim"
        shim.mkdir()
        real = shutil.which("git")
        (shim / "git").write_text('#!/usr/bin/env bash\nif [ "$1" = "tag" ] && [ "$2" = "-l" ]; then exit 0; fi\nexec "%s" "$@"\n' % real, encoding="utf-8")
        (shim / "git").chmod(0o755)
        code, v, err = r.resolve(EVENT_NAME="workflow_dispatch", INPUT_BUMP="patch", INPUT_DRY_RUN="false", SHA=r.sha, PATH=f"{shim}{os.pathsep}{os.environ['PATH']}")
        self.assertNotEqual(code, 0, "an existing target tag must stop the release")
        self.assertIn("tag v0.5.1 already exists", err)
        self.assertEqual(v, {}, "nothing is written to the outputs on failure")
        # Without the race the same repository simply moves on to the next version.
        code, v, err = r.resolve(EVENT_NAME="workflow_dispatch", INPUT_BUMP="patch", INPUT_DRY_RUN="false", SHA=r.sha)
        self.assertEqual((code, v.get("version")), (0, "0.5.2"), err)

    def test_bad_dispatch_inputs_are_refused(self):
        self.assertNotEqual(self.dispatch("huge")[0], 0)
        self.assertNotEqual(self.dispatch(sha="deadbeef")[0], 0, "a short hash")
        self.assertNotEqual(self.dispatch(sha="0" * 40)[0], 0, "a commit that is not in the checkout")
        self.assertNotEqual(self.repo.resolve(EVENT_NAME="schedule", SHA=self.repo.sha)[0], 0)
        self.assertNotEqual(self.repo.resolve(EVENT_NAME="pull_request", SHA=self.repo.sha)[0], 0)
        self.assertNotEqual(self.repo.resolve(SHA=self.repo.sha)[0], 0, "no event name")
        (self.repo.dir / "Cargo.toml").write_text("[workspace]\nmembers = []\n", encoding="utf-8")
        self.assertNotEqual(self.dispatch()[0], 0, "no version to bump")

    def test_tag_push_uses_the_tag_and_validates_it(self):
        self.repo.tag("v0.1.0")
        code, v, err = self.repo.resolve(EVENT_NAME="push", REF_NAME="v0.1.0", SHA=self.repo.sha)
        self.assertEqual(code, 0, err)
        self.assertEqual(v, {"tag": "v0.1.0", "version": "0.1.0", "ref": "v0.1.0", "sha": self.repo.sha, "prerelease": "false", "dry_run": "false"})
        self.repo.tag("v1.2.3-rc.1")
        code, v, _ = self.repo.resolve(EVENT_NAME="push", REF_NAME="v1.2.3-rc.1", SHA=self.repo.sha)
        self.assertEqual((code, v["version"], v["prerelease"]), (0, "1.2.3-rc.1", "true"))
        # An annotated tag is resolved to its commit.
        self.repo.tag("v2.0.0", annotated=True)
        code, v, err = self.repo.resolve(EVENT_NAME="push", REF_NAME="v2.0.0", SHA=self.repo.sha)
        self.assertEqual((code, v.get("sha")), (0, self.repo.sha), err)

    def test_malformed_tags_are_refused(self):
        for bad in ("v1", "v1.2", "v1.2.3.4", "v01.2.3", "v1.2.3-", "v1.2.3+build", "v1.2.x", "1.2.3", "release-1.2.3", "v1.2.3 ", "v1.2.3-rc_1", "v"):
            try:
                self.repo.tag(bad)
            except subprocess.CalledProcessError:
                pass  # git itself refuses some of these names
            code, v, _ = self.repo.resolve(EVENT_NAME="push", REF_NAME=bad, SHA=self.repo.sha)
            self.assertNotEqual(code, 0, f"{bad!r} was accepted")
            self.assertEqual(v, {})

    def test_a_tag_that_points_elsewhere_or_does_not_exist_is_refused(self):
        self.repo.tag("v0.3.0")
        newer = self.repo.commit("two")
        code, _, err = self.repo.resolve(EVENT_NAME="push", REF_NAME="v0.3.0", SHA=newer)
        self.assertNotEqual(code, 0)
        self.assertIn("points at", err)
        self.assertNotEqual(self.repo.resolve(EVENT_NAME="push", REF_NAME="v0.4.0", SHA=newer)[0], 0, "a tag that is not there")


SHA_A = "a" * 40
SHA_B = "b" * 40


def run(sha, status="completed", conclusion="success", created="2026-12-11T10:00:00Z", ident=1, event="push"):
    return {"databaseId": ident, "headSha": sha, "status": status, "conclusion": conclusion, "createdAt": created, "event": event}


class CheckCi(unittest.TestCase):
    def test_a_green_run_for_the_exact_commit_passes(self):
        ok, msg = check_ci.decide([run(SHA_A)], SHA_A)
        self.assertTrue(ok, msg)

    def test_missing_runs_fail(self):
        self.assertFalse(check_ci.decide([], SHA_A)[0])
        self.assertFalse(check_ci.decide(None, SHA_A)[0])
        self.assertFalse(check_ci.decide({"headSha": SHA_A}, SHA_A)[0])

    def test_a_green_run_for_another_commit_is_stale(self):
        ok, msg = check_ci.decide([run(SHA_B), run(SHA_B, ident=2)], SHA_A)
        self.assertFalse(ok)
        self.assertIn("no CI run for", msg)

    def test_failed_cancelled_and_unfinished_runs_fail(self):
        cases = (
            ("completed", "failure"),
            ("completed", "cancelled"),
            ("completed", "skipped"),
            ("completed", None),
            ("in_progress", None),
            ("queued", None),
            ("completed", "timed_out"),
            # Inconsistent data must not pass either: a run that is not finished is not green,
            # whatever its conclusion field says.
            ("in_progress", "success"),
            ("queued", "success"),
            (None, "success"),
        )
        for status, conclusion in cases:
            self.assertFalse(check_ci.decide([run(SHA_A, status, conclusion)], SHA_A)[0], (status, conclusion))

    def test_only_a_run_on_a_push_counts(self):
        # A pull-request run is filed under the branch's head commit but tested the merge with
        # the base branch: not the tree a tag on that commit releases.
        for event in ("pull_request", "pull_request_target", "workflow_dispatch", "schedule", None):
            ok, msg = check_ci.decide([run(SHA_A, event=event)], SHA_A)
            self.assertFalse(ok, f"a green {event} run was accepted")
            self.assertIn("push", msg)
        # A green pull-request run does not rescue a failed push run, nor hide a green one.
        red_push = run(SHA_A, "completed", "failure", created="2026-12-11T10:00:00Z", ident=1)
        green_pr = run(SHA_A, created="2026-12-11T11:00:00Z", ident=2, event="pull_request")
        self.assertFalse(check_ci.decide([red_push, green_pr], SHA_A)[0])
        red_pr = run(SHA_A, "completed", "failure", created="2026-12-11T11:00:00Z", ident=2, event="pull_request")
        self.assertTrue(check_ci.decide([run(SHA_A), red_pr], SHA_A)[0])
        # A run list without the event field cannot be judged.
        bare = {k: v for k, v in run(SHA_A).items() if k != "event"}
        self.assertFalse(check_ci.decide([bare], SHA_A)[0])

    def test_the_newest_run_decides(self):
        old_green = run(SHA_A, created="2026-12-11T10:00:00Z", ident=1)
        new_red = run(SHA_A, "completed", "failure", created="2026-12-11T11:00:00Z", ident=2)
        new_running = run(SHA_A, "in_progress", None, created="2026-12-11T12:00:00Z", ident=3)
        self.assertFalse(check_ci.decide([old_green, new_red], SHA_A)[0], "a later failed re-run revokes an earlier pass")
        self.assertFalse(check_ci.decide([new_red, old_green], SHA_A)[0], "whatever order the list is in")
        self.assertFalse(check_ci.decide([old_green, new_running], SHA_A)[0], "a re-run in progress is not yet green")
        old_red = run(SHA_A, "completed", "failure", created="2026-12-11T09:00:00Z", ident=0)
        self.assertTrue(check_ci.decide([old_red, old_green, run(SHA_B, "completed", "failure", created="2026-12-11T13:00:00Z", ident=9)], SHA_A)[0])

    def test_command_line(self):
        def call(stdin, *args):
            return subprocess.run([sys.executable, str(REL / "check_ci.py"), *args], input=stdin, capture_output=True, encoding="utf-8", errors="replace").returncode

        self.assertEqual(call(json.dumps([run(SHA_A)]), "--sha", SHA_A), 0)
        self.assertEqual(call(json.dumps([run(SHA_B)]), "--sha", SHA_A), 1)
        self.assertEqual(call("not json", "--sha", SHA_A), 1)
        self.assertEqual(call("", "--sha", SHA_A), 1)
        self.assertEqual(call(json.dumps([run(SHA_A)]), "--sha", "abc"), 2)
        self.assertEqual(call(json.dumps([run(SHA_A)])), 2)


CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"


def metadata(deps, extra_packages=()):
    """`cargo metadata` output of a one-member workspace with the given dependencies."""
    member = {"name": "mutation-core", "version": "0.1.0", "id": "path+file:///ws/crates/core#0.1.0", "source": None, "dependencies": list(deps)}
    serde = {"name": "serde", "version": "1.0.230", "id": f"{CRATES_IO}#serde@1.0.230", "source": CRATES_IO, "dependencies": []}
    return {"packages": [member, serde, *extra_packages], "workspace_members": [member["id"]]}


def dep(name="serde", req="=1.0.230", source=CRATES_IO, **more):
    return {"name": name, "req": req, "source": source, "kind": None, **more}


class Pins(unittest.TestCase):
    def test_exact_crates_io_pins_and_workspace_paths_pass(self):
        ok = metadata([dep(), dep("mut-editor", "*", None, path="/ws/crates/editor"), dep("x11rb", "=0.14.0", kind="dev", target="cfg(unix)")])
        self.assertEqual(check_pins.check(ok), [])
        self.assertEqual(check_pins.check(metadata([dep(req="=1.0.0-rc.1")])), [], "an exact pre-release is exact")

    def test_every_loose_requirement_is_refused(self):
        for req in ("1.0.230", "^1.0.230", "~1.0", "*", ">=1", "=1.0", "=1", "1", "", "=1.0.230, <2", ">=1.0.230, =1.0.230"):
            problems = check_pins.check(metadata([dep(req=req)]))
            self.assertEqual(len(problems), 1, f"`{req}` was accepted")
            self.assertIn("not an exact pin", problems[0])

    def test_git_other_registries_and_outside_paths_are_refused(self):
        git = "git+https://github.com/example/serde?rev=abc#abc"
        self.assertTrue(check_pins.check(metadata([dep(source=git)])), "a Git dependency")
        self.assertTrue(check_pins.check(metadata([dep(source="registry+https://example.invalid/index")])), "another registry")
        transitive = {"name": "evil", "version": "1.0.0", "id": f"{git}#evil@1.0.0", "source": git, "dependencies": []}
        problems = check_pins.check(metadata([dep()], [transitive]))
        self.assertEqual(len(problems), 1, "a Git source anywhere in the resolved graph")
        outside = {"name": "local", "version": "1.0.0", "id": "path+file:///elsewhere#1.0.0", "source": None, "dependencies": []}
        self.assertTrue(check_pins.check(metadata([dep()], [outside])), "a path package that is not a workspace member")

    def test_input_that_is_not_metadata_is_an_error_not_a_pass(self):
        def call(stdin, *args):
            return subprocess.run([sys.executable, str(ROOT / "scripts" / "check_pins.py"), *(args or ("--metadata", "-"))], input=stdin, capture_output=True, encoding="utf-8", errors="replace").returncode

        self.assertEqual(call(json.dumps(metadata([dep()]))), 0)
        self.assertEqual(call(json.dumps(metadata([dep(req="1")]))), 1)
        self.assertEqual(call(""), 2)
        self.assertEqual(call("{}"), 2)
        self.assertEqual(call(json.dumps({"packages": [], "workspace_members": []})), 1, "an empty workspace proves nothing")
        self.assertEqual(call("", "--bogus"), 2)
        self.assertEqual(call("", "--metadata", str(ROOT / "no-such-file.json")), 2)

    def test_the_real_workspace_passes(self):
        # The check CI runs, on this repository: what cargo resolved, the lockfile, the toolchain, the workflows.
        p = subprocess.run([sys.executable, str(ROOT / "scripts" / "check_pins.py")], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn("pinning policy holds", p.stdout)
        self.assertEqual(check_pins.check_repository(ROOT)[0], [])

    def test_a_moving_toolchain_is_refused(self):
        ok = '[toolchain]\nchannel = "1.99.0"\ncomponents = ["rustfmt", "clippy"]\n'
        self.assertEqual(check_pins.check_toolchain(ok), [])
        for channel in ("stable", "nightly", "1.99", "beta-2026-01-01", "nightly-2026-01-01", "", "1.99.0-beta.1"):
            self.assertTrue(check_pins.check_toolchain(ok.replace("1.99.0", channel)), f"channel `{channel}` was accepted")
        self.assertTrue(check_pins.check_toolchain('[toolchain]\ncomponents = ["rustfmt"]\n'), "no channel at all")
        self.assertTrue(check_pins.check_toolchain(ok + 'channel = "1.98.0"\n'), "two channels")

    def test_a_lockfile_with_another_source_is_refused(self):
        self.assertEqual(check_pins.check_lock(LOCK), [])
        git = LOCK.replace('name = "serde_json"\nversion = "1.0.157"\nsource = "registry+https://github.com/rust-lang/crates.io-index"', 'name = "serde_json"\nversion = "1.0.157"\nsource = "git+https://example.invalid/serde_json?rev=abc#abc"')
        self.assertNotEqual(git, LOCK)
        self.assertEqual(len(check_pins.check_lock(git)), 1)
        self.assertTrue(check_pins.check_lock("version = 4\n"), "an empty lockfile pins nothing")

    def test_actions_and_tools_in_workflows_must_be_pinned(self):
        sha = "3d3c42e5aac5ba805825da76410c181273ba90b1"
        good = f"jobs:\n  a:\n    steps:\n      - uses: actions/checkout@{sha} # v7.0.1\n      - name: Checkout\n        uses: owner/repo/path@{sha}\n      - run: cargo install --locked cargo-deny@0.20.2\n"
        self.assertEqual(check_pins.check_workflow("x.yml", good), [])
        for bad in ("actions/checkout@v7", "actions/checkout@v7.0.1", "actions/checkout@main", "actions/checkout", f"actions/checkout@{sha[:12]}", f"actions/checkout@{sha.upper()}", "./local-action", "docker://alpine:3"):
            problems = check_pins.check_workflow("x.yml", good.replace(f"actions/checkout@{sha}", bad))
            self.assertEqual(len(problems), 1, f"`{bad}` was accepted")
            self.assertIn("not pinned", problems[0])
        for bad in ("cargo install cargo-deny@0.20.2", "cargo install --locked cargo-deny", "cargo install --locked cargo-deny@0.20", "cargo install --locked --git https://example.invalid/x cargo-deny"):
            self.assertTrue(check_pins.check_workflow("x.yml", good.replace("cargo install --locked cargo-deny@0.20.2", bad)), f"`{bad}` was accepted")
        self.assertTrue(check_pins.check_workflow("x.yml", good + "        continue-on-error: true\n"))
        self.assertTrue(check_pins.check_workflow("x.yml", "jobs: {}\n"), "a workflow that uses nothing is not understood, not passed")


LOCK = """# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "mutation-core"
version = "0.1.0"
dependencies = [
 "serde",
 "serde_json",
]

[[package]]
name = "serde"
version = "1.0.230"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaa"

[[package]]
name = "serde_json"
version = "1.0.157"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "bbbb"
dependencies = [
 "serde",
]

[[package]]
name = "xtask"
version = "0.1.0"
dependencies = [
 "mutation-core",
]
"""


class VerifyLock(unittest.TestCase):
    def stamped(self, version="0.2.0"):
        return LOCK.replace('name = "mutation-core"\nversion = "0.1.0"', f'name = "mutation-core"\nversion = "{version}"').replace('name = "xtask"\nversion = "0.1.0"', f'name = "xtask"\nversion = "{version}"')

    def test_only_workspace_versions_changed(self):
        self.assertEqual(verify_lock.compare(LOCK, self.stamped(), "0.2.0"), [])
        self.assertEqual(verify_lock.compare(LOCK, LOCK, "0.1.0"), [], "stamping the version that is already there")

    def test_external_changes_are_refused(self):
        after = self.stamped()
        cases = {
            "version": after.replace('version = "1.0.230"', 'version = "1.0.231"'),
            "checksum": after.replace('checksum = "aaaa"', 'checksum = "cccc"'),
            "source": after.replace('name = "serde_json"\nversion = "1.0.157"\nsource = "registry+https://github.com/rust-lang/crates.io-index"', 'name = "serde_json"\nversion = "1.0.157"\nsource = "git+https://example.invalid/serde_json"'),
            "added": after + '\n[[package]]\nname = "sneaky"\nversion = "9.9.9"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "dddd"\n',
            "removed": after.replace('[[package]]\nname = "serde"\nversion = "1.0.230"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "aaaa"\n\n', ""),
            "external deps": after.replace('checksum = "bbbb"\ndependencies = [\n "serde",\n]', 'checksum = "bbbb"\ndependencies = [\n "serde",\n "sneaky",\n]'),
        }
        for name, text in cases.items():
            self.assertNotEqual(verify_lock.compare(LOCK, text, "0.2.0"), [], f"a changed external {name} was accepted")

    def test_workspace_changes_other_than_the_version_are_refused(self):
        after = self.stamped()
        self.assertNotEqual(verify_lock.compare(LOCK, after, "0.3.0"), [], "the lock says 0.2.0, the release is 0.3.0")
        self.assertNotEqual(verify_lock.compare(LOCK, after.replace('name = "xtask"\nversion = "0.2.0"', 'name = "xtask"\nversion = "0.1.0"'), "0.2.0"), [], "one crate was not stamped")
        self.assertNotEqual(verify_lock.compare(LOCK, after.replace(' "serde",\n "serde_json",\n]', ' "serde",\n]'), "0.2.0"), [], "a workspace crate lost a dependency")
        self.assertNotEqual(verify_lock.compare(LOCK, after.replace('name = "xtask"', 'name = "ytask"'), "0.2.0"), [], "a workspace crate was renamed")
        self.assertNotEqual(verify_lock.compare(LOCK, "version = 4\n", "0.2.0"), [], "an empty lockfile")

    def test_the_real_lockfile_parses_and_matches_itself(self):
        text = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
        packages = verify_lock.parse(text)
        own = sorted(p["name"] for p in packages if "source" not in p)
        self.assertEqual(own, ["mutation-clap", "mutation-core", "mutation-editor", "mutation-vst3", "xtask"])
        self.assertGreater(len(packages), 200)
        version = own and next(p["version"] for p in packages if p["name"] == "mutation-core")
        self.assertEqual(verify_lock.compare(text, text, version), [])
        # No Git or path-registry sources anywhere in the graph.
        self.assertTrue(all(p.get("source", "registry+https://github.com/rust-lang/crates.io-index") == "registry+https://github.com/rust-lang/crates.io-index" for p in packages))

    def test_malformed_lockfiles_are_errors_not_passes(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = Path(d) / "a.lock", Path(d) / "b.lock"
            a.write_text(LOCK, encoding="utf-8")
            b.write_text(LOCK + "\n[[package]]\nname = \"broken\"\n", encoding="utf-8")
            code = subprocess.run([sys.executable, str(REL / "verify_lock.py"), str(a), str(b), "0.1.0"], capture_output=True, encoding="utf-8", errors="replace").returncode
            self.assertEqual(code, 1)
            code = subprocess.run([sys.executable, str(REL / "verify_lock.py"), str(a), str(Path(d) / "missing.lock"), "0.1.0"], capture_output=True, encoding="utf-8", errors="replace").returncode
            self.assertEqual(code, 1)
            self.assertEqual(subprocess.run([sys.executable, str(REL / "verify_lock.py"), str(a), str(a), "0.1.0"], capture_output=True, encoding="utf-8", errors="replace").returncode, 0)


class StampVersion(unittest.TestCase):
    """Runs the real stamp script in a copy of a tiny workspace with a stand-in `cargo`."""

    def workspace(self, cargo_script):
        d = Path(tempfile.mkdtemp(prefix="mut-stamp-test-"))
        self.addCleanup(shutil.rmtree, d, True)
        (d / "Cargo.toml").write_text('[workspace]\nmembers = ["a"]\n\n[workspace.package]\nversion = "0.1.0"\nedition = "2021"\n\n[workspace.dependencies]\nserde = "=1.0.230"\n', encoding="utf-8")
        (d / "Cargo.lock").write_text(LOCK, encoding="utf-8")
        cargo = d / "fake-cargo"
        cargo.write_text("#!/usr/bin/env bash\n" + cargo_script, encoding="utf-8")
        cargo.chmod(0o755)
        return d, cargo

    def stamp(self, d, cargo, version):
        return subprocess.run([BASH, str(REL / "stamp_version.sh"), version], cwd=d, env=dict(os.environ, CARGO=str(cargo)), capture_output=True, encoding="utf-8", errors="replace")

    def test_a_clean_stamp(self):
        # What `cargo update --workspace` does: rewrite the workspace crates' versions.
        d, cargo = self.workspace('v=$(sed -n \'/^\\[workspace.package\\]/,/^\\[/{s/^version = "\\(.*\\)"$/\\1/p}\' Cargo.toml | head -1)\npython3 - "$v" <<\'PY\'\nimport re,sys\ns=open("Cargo.lock", encoding="utf-8").read()\nfor n in ("mutation-core","xtask"):\n    s=s.replace(\'name = "%s"\\nversion = "0.1.0"\' % n, \'name = "%s"\\nversion = "%s"\' % (n, sys.argv[1]))\nopen("Cargo.lock", "w", encoding="utf-8").write(s)\nPY\n')
        p = self.stamp(d, cargo, "0.4.2")
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        self.assertIn('version = "0.4.2"', (d / "Cargo.toml").read_text(encoding="utf-8"))
        self.assertIn('serde = "=1.0.230"', (d / "Cargo.toml").read_text(encoding="utf-8"), "only the workspace version line is touched")
        self.assertIn('name = "xtask"\nversion = "0.4.2"', (d / "Cargo.lock").read_text(encoding="utf-8"))

    def test_a_lockfile_that_drifts_stops_the_build(self):
        d, cargo = self.workspace('sed -i \'s/version = "1.0.230"/version = "1.0.231"/\' Cargo.lock\n')
        p = self.stamp(d, cargo, "0.4.2")
        self.assertNotEqual(p.returncode, 0, "an external dependency changed during the stamp")
        self.assertIn("Cargo.lock changed beyond", p.stdout + p.stderr)

    def test_a_lockfile_that_was_not_refreshed_stops_the_build(self):
        d, cargo = self.workspace("exit 0\n")
        p = self.stamp(d, cargo, "0.4.2")
        self.assertNotEqual(p.returncode, 0, "the workspace crates still say 0.1.0")

    def test_a_stamp_that_does_not_land_stops_the_build(self):
        d, cargo = self.workspace("exit 0\n")
        (d / "Cargo.toml").write_text('[workspace]\nmembers = ["a"]\n\n[package]\nversion = "0.1.0"\n', encoding="utf-8")
        p = self.stamp(d, cargo, "0.4.2")
        self.assertNotEqual(p.returncode, 0)
        self.assertIn("version stamp failed", p.stdout + p.stderr)

    def test_bad_versions_are_refused_before_anything_is_touched(self):
        d, cargo = self.workspace("exit 0\n")
        before = (d / "Cargo.toml").read_text(encoding="utf-8")
        for bad in ("", "1.2", "v1.2.3", "1.2.3; rm -rf x", "01.2.3", "1.2.3-"):
            p = self.stamp(d, cargo, bad) if bad else subprocess.run([BASH, str(REL / "stamp_version.sh")], cwd=d, capture_output=True, encoding="utf-8", errors="replace")
            self.assertNotEqual(p.returncode, 0, repr(bad))
            self.assertEqual((d / "Cargo.toml").read_text(encoding="utf-8"), before)


class Inventory(unittest.TestCase):
    def log(self, targets, failed=None, empty=None, ignored=None):
        lines = []
        for t in targets:
            if t.startswith("unit:"):
                source = "main" if t == "unit:xtask" else "lib"
                lines.append(f"     Running unittests src/{source}.rs (target/debug/deps/{t[5:]}-0123456789abcdef)")
            else:
                lines.append(f"     Running {t} (target/debug/deps/x)")
            if t == failed:
                lines.append("test result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out")
            elif t == empty:
                lines.append("test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out")
            elif t == ignored:
                lines.append("test result: ok. 5 passed; 0 failed; 2 ignored; 0 measured; 0 filtered out")
            else:
                lines.append("test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out")
        return "\n".join(lines)

    # The acceptance targets the design document names. The core's files carry a topic after the gate number.
    MANDATORY = ("mut01_", "mut02_", "mut03_", "mut04_", "mut05_", "mut06_", "mut07_", "mut12_", "mut08_editor.rs", "mut09_clap_abi.rs", "mut09_clap_gui.rs", "mut10_vst3_abi.rs", "mut10_vst3_gui.rs")

    def tree(self, files):
        """A stand-in repository with the given test files (crate/name) and one unit test per crate."""
        root = Path(tempfile.mkdtemp(prefix="mut-inventory-test-"))
        self.addCleanup(shutil.rmtree, root, True)
        for crate in ("core", "editor", "clap", "vst3"):
            (root / "crates" / crate / "src").mkdir(parents=True)
            (root / "crates" / crate / "tests" / "common").mkdir(parents=True)
            (root / "crates" / crate / "tests" / "common" / "mod.rs").write_text("// a module, not a target\n", encoding="utf-8")
            (root / "crates" / crate / "Cargo.toml").write_text(f'[package]\nname = "mutation-{crate}"\n\n[lib]\nname = "mut_{crate}"\n', encoding="utf-8")
            (root / "crates" / crate / "src" / "lib.rs").write_text("#[test]\nfn t() {}\n", encoding="utf-8")
        for name in files:
            crate, file = name.split("/")
            (root / "crates" / crate / "tests" / file).write_text("#[test]\nfn t() {}\n", encoding="utf-8")
        return root

    COMPLETE = [f"core/mut{n:02d}_x.rs" for n in (1, 2, 3, 4, 5, 6, 7, 12)] + ["editor/mut08_editor.rs", "clap/mut09_clap_abi.rs", "clap/mut09_clap_gui.rs", "vst3/mut10_vst3_abi.rs", "vst3/mut10_vst3_gui.rs"]

    def test_every_mandatory_acceptance_target_must_exist(self):
        root = self.tree(self.COMPLETE)
        self.assertEqual(check_test_inventory.missing_mandatory(root), [])
        self.assertEqual(len(check_test_inventory.expected_targets(root)), 13, "tests/common/mod.rs is a module, not a target")
        self.assertNotIn("tests/mod.rs", check_test_inventory.expected_targets(root))
        for gone in self.COMPLETE:
            missing = check_test_inventory.missing_mandatory(self.tree([f for f in self.COMPLETE if f != gone]))
            self.assertEqual(len(missing), 1, f"{gone} was removed and nothing was reported")
            self.assertIn(gone.split("/")[1].split("_x")[0], missing[0])
        # A file with a similar name does not stand in for a mandatory one, and one in the wrong crate does not either.
        self.assertTrue(check_test_inventory.missing_mandatory(self.tree([f.replace("mut09_clap_gui", "mut09_clap_gui_old") for f in self.COMPLETE])))
        self.assertTrue(check_test_inventory.missing_mandatory(self.tree([f.replace("vst3/mut10_vst3_abi", "clap/mut10_vst3_abi") for f in self.COMPLETE])))
        self.assertTrue(check_test_inventory.missing_mandatory(self.tree([f.replace("core/mut12_x", "editor/mut12_x") for f in self.COMPLETE])))

    def test_the_repository_has_every_mandatory_acceptance_target(self):
        expected = check_test_inventory.expected_targets()
        self.assertEqual(check_test_inventory.missing_mandatory(), [], "a mandatory acceptance target is not in the repository")
        for name in self.MANDATORY:
            self.assertTrue(any(t.startswith(f"tests/{name}") for t in expected), f"no test target for {name}")
        self.assertNotIn("tests/mod.rs", expected, "tests/common/mod.rs is a module, not a target")

    def test_unit_tests_are_test_targets_too(self):
        units = check_test_inventory.expected_unit_targets()
        for unit in ("unit:mut_core", "unit:xtask"):
            self.assertIn(unit, units, "a member whose sources have tests")
        expected = check_test_inventory.expected_targets() + units
        self.assertEqual(check_test_inventory.check(self.log(expected), expected)[0], [])
        # `cargo test --workspace --exclude xtask`, or `-p mutation-core`: the package tests are gone.
        without = [t for t in expected if t != "unit:xtask"]
        self.assertEqual(check_test_inventory.check(self.log(without), expected)[0], ["unit:xtask did not run"])
        self.assertEqual(check_test_inventory.check(self.log(expected, empty="unit:mut_core"), expected)[0], ["unit:mut_core ran no tests"])
        # The executable's name on Windows.
        windows = self.log(expected).replace("/", "\\").replace("0123456789abcdef)", "0123456789abcdef.exe)")
        self.assertEqual(check_test_inventory.check(windows, expected)[0], [])

    def test_a_coloured_log_is_read_like_a_plain_one(self):
        # CI sets CARGO_TERM_COLOR=always: cargo then styles its status words even in a file.
        expected = check_test_inventory.expected_targets() + check_test_inventory.expected_unit_targets()
        plain = self.log(expected)
        coloured = plain.replace("     Running", "\x1b[1m\x1b[92m     Running\x1b[0m").replace("test result: ok.", "test result: \x1b[32mok\x1b[0m.")
        self.assertNotEqual(coloured, plain)
        self.assertEqual(check_test_inventory.check(coloured, expected)[0], [])
        self.assertEqual(check_test_inventory.check(self.log(expected[:-1]).replace("     Running", "\x1b[1m\x1b[92m     Running\x1b[0m"), expected)[0], [f"{expected[-1]} did not run"])

    def test_a_complete_log_passes_and_gaps_fail(self):
        expected = check_test_inventory.expected_targets(self.tree(self.COMPLETE))
        self.assertEqual(check_test_inventory.check(self.log(expected), expected)[0], [])
        problems, _ = check_test_inventory.check(self.log(expected[:-1]), expected)
        self.assertEqual(problems, [f"{expected[-1]} did not run"], "a test target that was filtered out")
        problems, _ = check_test_inventory.check(self.log(expected, failed=expected[2]), expected)
        self.assertEqual(len(problems), 1)
        problems, _ = check_test_inventory.check(self.log(expected, empty=expected[3]), expected)
        self.assertEqual(problems, [f"{expected[3]} ran no tests"], "a target whose tests were all compiled out")
        problems, _ = check_test_inventory.check(self.log(expected, ignored=expected[4]), expected)
        self.assertEqual(problems, [f"{expected[4]} ignored 2 test(s)"], "an ignored test is a test that did not run")
        self.assertNotEqual(check_test_inventory.check("", expected)[0], [])
        # Windows path separators in the log are understood.
        windows = self.log(expected).replace("Running tests/", "Running tests\\")
        self.assertEqual(check_test_inventory.check(windows, expected)[0], [])

    def test_a_test_that_says_not_run_fails_the_run_when_a_display_is_required(self):
        expected = check_test_inventory.expected_targets(self.tree(self.COMPLETE))
        log = self.log(expected) + "\nNOT RUN: no display (set DISPLAY, or run under xvfb-run)\n"
        self.assertEqual(check_test_inventory.check(log, expected)[0], [], "without the requirement the line is only counted")
        problems, _ = check_test_inventory.check(log, expected, require_display=True)
        self.assertEqual(len(problems), 1)
        self.assertIn("did not run although a display is required", problems[0])
        self.assertEqual(check_test_inventory.check(self.log(expected), expected, require_display=True)[0], [])
        self.assertEqual(check_test_inventory.not_run_lines("\x1b[33mNOT RUN\x1b[0m: x\nrun\n"), ["NOT RUN: x"])

    def test_the_command_line_reads_the_requirement_from_the_environment(self):
        expected = check_test_inventory.expected_targets() + check_test_inventory.expected_unit_targets()
        complete = not check_test_inventory.missing_mandatory()
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "test.log"

            def call(text, *args, **env):
                log.write_text(text, encoding="utf-8")
                full = {k: v for k, v in os.environ.items() if k != "MUT_REQUIRE_DISPLAY"}
                full.update(env)
                return subprocess.run([sys.executable, str(ROOT / "scripts" / "check_test_inventory.py"), *args, str(log)], env=full, capture_output=True, encoding="utf-8", errors="replace")

            good = self.log(expected)
            skipped = good + "\nNOT RUN: no display\n"
            self.assertEqual(call(good).returncode, 0 if complete else 1)
            self.assertEqual(call(skipped).returncode, 0 if complete else 1, "a NOT RUN line without the requirement")
            p = call(skipped, MUT_REQUIRE_DISPLAY="1")
            self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
            self.assertIn("display is required", p.stdout)
            self.assertEqual(call(skipped, "--require-display").returncode, 1)
            self.assertEqual(call(self.log(expected[1:])).returncode, 1)
            self.assertEqual(call(self.log(expected, ignored=expected[0])).returncode, 1)
            self.assertEqual(subprocess.run([sys.executable, str(ROOT / "scripts" / "check_test_inventory.py")], capture_output=True, encoding="utf-8", errors="replace").returncode, 2)


class MutationRepair(unittest.TestCase):
    """A mutation run that was killed outright is repaired at the next start, without destroying newer work."""

    def setUp(self):
        import mutation_check

        self.m = mutation_check
        self.saved = (mutation_check.ROOT, mutation_check.BACKUP)
        self.tmp = tempfile.TemporaryDirectory()
        root = Path(self.tmp.name)
        mutation_check.ROOT, mutation_check.BACKUP = root, root / "target" / "mutation-backup"
        (root / "src").mkdir()
        self.file = root / "src" / "engine.rs"

    def tearDown(self):
        self.m.ROOT, self.m.BACKUP = self.saved
        self.tmp.cleanup()

    def kill_during(self, original, mutated):
        self.file.write_text(mutated, encoding="utf-8")
        return self.m.save_backup(Path("src/engine.rs"), original, mutated)

    def test_a_file_left_mutated_is_restored(self):
        backup = self.kill_during("good", "broken")
        self.assertTrue(self.m.repair_interrupted_run())
        self.assertEqual(self.file.read_text(encoding="utf-8"), "good")
        self.assertFalse(backup.exists())

    def test_a_file_changed_since_is_left_alone_and_the_run_stops(self):
        backup = self.kill_during("good", "broken")
        self.file.write_text("the user's newer work", encoding="utf-8")
        self.assertFalse(self.m.repair_interrupted_run())
        self.assertEqual(self.file.read_text(encoding="utf-8"), "the user's newer work")
        self.assertTrue(backup.exists(), "the backup stays for the user to compare")

    def test_a_file_already_repaired_only_loses_its_backup(self):
        backup = self.kill_during("good", "broken")
        self.file.write_text("good", encoding="utf-8")
        self.assertTrue(self.m.repair_interrupted_run())
        self.assertEqual(self.file.read_text(encoding="utf-8"), "good")
        self.assertFalse(backup.exists())

    def test_an_incomplete_or_unreadable_backup_restores_nothing(self):
        self.file.write_text("current", encoding="utf-8")
        self.m.BACKUP.joinpath("src").mkdir(parents=True)
        self.m.BACKUP.joinpath("src", "engine.rs.json.partial").write_text('{"file": "src/engine.rs", "orig', encoding="utf-8")
        self.m.BACKUP.joinpath("src", "other.rs.json").write_text("", encoding="utf-8")
        self.assertFalse(self.m.repair_interrupted_run(), "an unreadable backup stops the run")
        self.assertEqual(self.file.read_text(encoding="utf-8"), "current")
        self.assertFalse(self.m.BACKUP.joinpath("src", "engine.rs.json.partial").exists())

    def test_the_list_is_well_formed(self):
        names = [m[0] for m in self.m.MUTATIONS]
        self.assertEqual(len(names), len(set(names)), "every mutation has its own name")
        self.assertGreaterEqual(len(names), 19, "the defects the design document names")
        for name, what, rel, old, new, args in self.m.MUTATIONS:
            self.assertTrue(name and what and old and old != new, name)
            self.assertFalse(Path(rel).is_absolute() or ".." in Path(rel).parts, f"{name}: {rel} leaves the repository")
            self.assertTrue(args and (args[0] == self.m.PY or args[0] == "-p"), f"{name}: no guarding test")


class Workflows(unittest.TestCase):
    """Static checks of the workflow files: what must never be weakened by an edit."""

    def setUp(self):
        self.ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        self.release = (ROOT / ".github" / "workflows" / "release.yml").read_text(encoding="utf-8")

    def test_every_action_is_pinned_to_a_commit(self):
        for name, text in (("ci.yml", self.ci), ("release.yml", self.release)):
            uses = re.findall(r"uses:\s*(\S+)", text)
            self.assertTrue(uses, name)
            for u in uses:
                self.assertRegex(u, r"^[\w.-]+/[\w.-]+@[0-9a-f]{40}$", f"{name}: `{u}` is not pinned to a commit SHA")
            self.assertEqual(check_pins.check_workflow(name, text), [])

    @staticmethod
    def jobs(text):
        """Splits a workflow into {job name: its text}."""
        body = text[text.index("\njobs:\n") + len("\njobs:\n"):]
        parts = re.split(r"(?m)^  ([A-Za-z0-9_-]+):\n", body)
        return dict(zip(parts[1::2], parts[2::2]))

    def test_permissions_are_read_only_except_for_publishing(self):
        self.assertIn("permissions:\n  contents: read", self.ci)
        self.assertIn("permissions:\n  contents: read", self.release)
        for name, text in (("ci.yml", self.ci), ("release.yml", self.release)):
            self.assertNotIn("write-all", text, name)
        # Every permission that is granted for writing, whatever its scope.
        written = lambda text: re.findall(r"(?m)^\s*([a-z-]+):\s*write\b", text)  # noqa: E731
        self.assertEqual(written(self.ci), [], "CI never writes")
        self.assertEqual(written(self.release), ["contents"], "exactly one job may write, and only contents")
        jobs = self.jobs(self.release)
        self.assertEqual(sorted(jobs), ["build", "publish", "version"])
        self.assertEqual(written(jobs["publish"]), ["contents"])
        self.assertIn("if: needs.version.outputs.dry_run != 'true'", jobs["publish"], "a dry run never reaches the publishing job")
        self.assertIn("needs: [version, build]", jobs["publish"])
        # Nothing outside the publishing job creates a tag or a release.
        for name in ("version", "build"):
            self.assertNotRegex(jobs[name], r"action-gh-release|gh release create|git tag\b|git push", f"the {name} job publishes")

    def test_a_manual_release_run_is_a_dry_run_by_default(self):
        inputs = self.release[self.release.index("workflow_dispatch:"):self.release.index("\npermissions:")]
        dry = inputs[inputs.index("dry_run:"):]
        self.assertIn("type: boolean", dry)
        self.assertIn("default: true", dry, "a dispatch publishes only when the box is unticked")
        self.assertNotIn("default: false", dry)

    def test_release_uses_the_tested_scripts_and_never_persists_credentials(self):
        for script in ("resolve_version.sh", "check_ci.py", "stamp_version.sh", "archive.sh", "notes.sh"):
            self.assertIn(f"scripts/release/{script}", self.release, f"release.yml does not run {script}")
        checkouts = self.release.count("uses: actions/checkout@")
        self.assertEqual(checkouts, 3)
        self.assertEqual(self.release.count("persist-credentials: false"), checkouts, "every checkout of the release drops its credentials")
        self.assertNotIn("secrets.PAT", self.release)
        self.assertNotRegex(self.release, r"git push|git commit", "a release never commits or pushes from the workflow")
        self.assertIn("cancel-in-progress: false", self.release)
        self.assertIn("group: release", self.release, "one release at a time")
        self.assertIn("fail-fast: true", self.release)
        self.assertNotIn("schedule:", self.release)
        self.assertNotIn("branches:", self.release, "no publication on branch pushes")
        self.assertIn("--json databaseId,headSha,status,conclusion,createdAt,event", self.release, "check_ci.py needs the event of each run")
        self.assertIn('check_ci.py --sha "$SHA"', self.release, "CI is checked for the exact commit")
        # The stamp script compares the lockfile before and after: the release cannot go on with a changed graph.
        stamp = (REL / "stamp_version.sh").read_text(encoding="utf-8")
        self.assertIn("verify_lock.py", stamp)
        archive = (REL / "archive.sh").read_text(encoding="utf-8")
        for needle in ("sha256sum -c SHA256SUMS", 'xtask abi-smoke --package "$pkg" --expect-version "$version"', "target/release-smoke"):
            self.assertIn(needle, archive, "the archive is unpacked, verified and smoke-tested before it is uploaded")

    def test_ci_runs_the_full_gate_on_both_systems_without_a_hard_coded_version(self):
        jobs = self.jobs(self.ci)
        self.assertEqual(sorted(jobs), ["audit", "linux", "windows"])
        self.assertIn("ubuntu-22.04", jobs["linux"])
        self.assertIn("windows-2022", jobs["windows"])
        self.assertNotIn("needs:", self.ci, "the two systems run side by side, neither waits for the other")
        self.assertRegex(self.ci, r"(?m)^on:\n  push:\n    branches: \[main\]\n  pull_request:\n  workflow_dispatch:\n")
        # Each system runs every step of the gate itself: once in the file is not enough.
        for system in ("linux", "windows"):
            for needle in (
                "cargo fmt --all -- --check",
                "cargo clippy --workspace --all-targets --locked -- -D warnings",
                "cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log",
                "scripts/check_test_inventory.py test.log",
                "cargo build --workspace --release --locked",
                "cargo xtask package",
                "sha256sum -c SHA256SUMS",
                'cargo xtask abi-smoke --package "$RUNNER_TEMP/unpacked/$PACKAGE" --expect-version "$VERSION"',
                "scripts/test_release_scripts.py --package",
                "cargo xtask bench --seconds 5",
            ):
                self.assertIn(needle, jobs[system], f"the {system} job lost `{needle}`")
            # The display is required for the tests and for the inventory check that reads their log.
            self.assertGreaterEqual(jobs[system].count('MUT_REQUIRE_DISPLAY: "1"'), 2, f"the {system} job does not require a display")
            self.assertLess(jobs[system].index("cargo xtask package"), jobs[system].index("cargo xtask abi-smoke"), "the smoke test loads what was packaged")
        for needle in ("cargo deny check licenses sources", "cargo about generate about.hbs", "scripts/check_pins.py"):
            self.assertIn(needle, jobs["audit"], f"the audit job lost `{needle}`")
        # cargo-about installs its command only with the `cli` feature (without it, `cargo install`
        # succeeds and installs nothing), and each tool is run once right after it is installed.
        installs = [line.strip() for line in jobs["audit"].splitlines() if line.strip().startswith("cargo install")]
        self.assertEqual(installs, ["cargo install --locked cargo-deny@0.20.2", "cargo install --locked --features cli cargo-about@0.9.2"])
        for check in ("cargo deny --version", "cargo about --version"):
            self.assertIn(check, jobs["audit"])
        self.assertIn("cancel-in-progress: true", self.ci)
        # No subset of the suite: a `cargo test` line is the whole workspace, or the build of it.
        # The one exception is a second run, on Linux and after the whole suite, of the embedding
        # tests on a single CPU core (the scheduling in which an editor thread's teardown raced
        # with the host's thread): it adds to the suite and replaces nothing.
        whole = ("cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log", "cargo test --workspace --locked --no-run")
        again = "taskset -c 0 cargo test --locked -p mutation-clap -p mutation-vst3 --test mut09_clap_gui --test mut10_vst3_gui"
        seen_again = 0
        for line in self.ci.splitlines():
            command = line.strip()
            if command.startswith("#") or "cargo test" not in command:
                continue
            command = command.removeprefix("run: ").removeprefix("xvfb-run -a ")
            if command == again:
                seen_again += 1
                continue
            self.assertIn(command, whole, f"ci.yml runs a subset of the tests: `{line.strip()}`")
        self.assertEqual(seen_again, 1, "the one-core run of the embedding tests")
        self.assertIn(again, jobs["linux"])
        self.assertLess(jobs["linux"].index(whole[0]), jobs["linux"].index(again), "the one-core run comes after the whole suite")
        self.assertIn("xvfb-run -a cargo test --workspace", jobs["linux"], "the Linux suite runs under a real X server")
        for text in (self.ci, self.release):
            self.assertNotIn("continue-on-error", text, "a step that may fail without failing the job")
            self.assertNotRegex(text, r"mutation-0\.\d+\.\d+", "a package path with a hard-coded version")
        # The software OpenGL used for the Windows embedding tests is pinned by hash and never packaged.
        self.assertRegex(self.ci, r"\$sha = \"[0-9a-f]{64}\"")
        self.assertIn("Mesa archive checksum mismatch", self.ci)


class LocaleIndependence(unittest.TestCase):
    """The scripts read UTF-8 sources and logs. A Windows runner's Python defaults to the ANSI code
    page: a sibling's first CI run that reached the inventory check died there with a UnicodeDecodeError."""

    SCRIPTS = sorted(p for d in ("scripts", "scripts/release") for p in (ROOT / d).glob("*.py"))
    ASCII = dict(LC_ALL="C", LANG="C", PYTHONUTF8="0", PYTHONCOERCECLOCALE="0")

    def test_every_text_read_write_and_subprocess_names_its_encoding(self):
        self.assertGreaterEqual(len(self.SCRIPTS), 8)
        for path in self.SCRIPTS:
            source = path.read_text(encoding="utf-8")
            # Written in two halves so that this file does not contain what it forbids.
            for needle in (".read_text" + "()", "text=" + "True", "universal_" + "newlines", "json.load(sys." + "stdin)"):
                self.assertFalse(needle in source, f"{path.name} leaves an encoding to the locale: `{needle}`")
            for call in re.findall(r"\bopen\([^()]*(?:\([^()]*\)[^()]*)*\)", source):
                binary = re.search(r"""["'][rwa]b["']""", call)
                self.assertTrue(binary or "encoding=" in call, f"{path.name}: `{call}` opens text without an encoding")
            for call in re.findall(r"\.write_text\((?:[^()]|\([^()]*\))*\)", source):
                self.assertIn("encoding=", call, f"{path.name}: `{call[:60]}` writes text without an encoding")
            # A pipe is text too: every subprocess that captures output names its encoding.
            for call in re.findall(r"subprocess\.(?:run|Popen|check_output)\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)", source):
                if "capture_output" in call or "stdout=subprocess.PIPE" in call or "input=" in call:
                    self.assertIn("encoding=", call, f"{path.name}: `{call[:70]}` reads a pipe without an encoding")

    def test_the_inventory_check_reads_the_sources_under_an_ascii_locale(self):
        # The strictest stand-in for a foreign code page that a Linux machine offers: with the C
        # locale and Python's UTF-8 mode and locale coercion switched off, the default is ASCII.
        self.assertTrue(any(ord(c) > 127 for f in (ROOT / "crates").rglob("src/*.rs") for c in f.read_text(encoding="utf-8")), "no non-ASCII source left to trip over")
        env = dict(os.environ, **self.ASCII)
        with tempfile.TemporaryDirectory() as d:
            log = Path(d) / "test.log"
            log.write_text("     Running unittests src/lib.rs (target/debug/deps/mut_core-0123456789abcdef)\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured — naïve ünïcödé in a log\n", encoding="utf-8")
            p = subprocess.run([sys.executable, str(ROOT / "scripts" / "check_test_inventory.py"), str(log)], env=env, capture_output=True, encoding="utf-8", errors="replace")
        self.assertNotIn("Traceback", p.stderr, p.stderr)
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)  # a log with almost nothing in it: targets are missing, and it says so
        self.assertIn("mut01", p.stdout + p.stderr)

    def test_the_other_scripts_run_under_an_ascii_locale(self):
        env = dict(os.environ, **self.ASCII)
        # The pin check reads cargo's output, the lockfile, the toolchain file and the workflows.
        p = subprocess.run([sys.executable, str(ROOT / "scripts" / "check_pins.py")], cwd=ROOT, env=env, capture_output=True, encoding="utf-8", errors="replace")
        self.assertNotIn("Traceback", p.stderr, p.stderr)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        # The mutation list is checked against the sources, which hold non-ASCII text too.
        p = subprocess.run([sys.executable, str(ROOT / "scripts" / "mutation_check.py"), "--list"], cwd=ROOT, env=env, capture_output=True, encoding="utf-8", errors="replace")
        self.assertNotIn("Traceback", p.stderr, p.stderr)
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        # The lock comparison and the CI decision, on input with non-ASCII bytes in it.
        with tempfile.TemporaryDirectory() as d:
            lock = Path(d) / "Cargo.lock"
            lock.write_text("# naïve\n" + LOCK, encoding="utf-8")
            p = subprocess.run([sys.executable, str(REL / "verify_lock.py"), str(lock), str(lock), "0.1.0"], env=env, capture_output=True, encoding="utf-8", errors="replace")
            self.assertEqual(p.returncode, 0, p.stdout + p.stderr)
        runs = json.dumps([dict(run(SHA_A), displayTitle="fix: naïve ünïcödé")], ensure_ascii=False)
        p = subprocess.run([sys.executable, str(REL / "check_ci.py"), "--sha", SHA_A], input=runs, env=env, capture_output=True, encoding="utf-8", errors="replace")
        self.assertEqual(p.returncode, 0, p.stdout + p.stderr)

    def test_the_workflows_put_python_in_utf8_mode(self):
        for name in ("ci.yml", "release.yml"):
            self.assertIn('PYTHONUTF8: "1"', (ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8"), name)


def workspace_version():
    for line in (ROOT / "Cargo.toml").read_text(encoding="utf-8").splitlines():
        if line.startswith("version = "):
            return line.split('"')[1]
    raise AssertionError("no workspace version in Cargo.toml")


PLATFORM = "windows" if os.name == "nt" else "linux"
# Where `--package` looks for the built package: `dist/`, unless `--package-root DIR` says otherwise.
PACKAGE_ROOT = ROOT / "dist"
VST3_BINARY = "Mutation.vst3/Contents/x86_64-win/Mutation.vst3" if os.name == "nt" else "Mutation.vst3/Contents/x86_64-linux/Mutation.so"
PAYLOAD = ("INSTALL.txt", "LICENSE", "Mutation.clap", VST3_BINARY, "THIRD-PARTY-NOTICES.md")


def xtask(*args):
    return subprocess.run(["cargo", "xtask", *args], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")


class EvidenceScrub(unittest.TestCase):
    """Evidence files must not publish the directory layout of the machine they were made on."""

    def test_local_paths_are_replaced_and_everything_else_is_kept(self):
        root, parent = str(ROOT), str(ROOT.parent)
        text = (
            f"   Compiling mutation-core v0.1.0 ({root}/crates/core)\n"
            f"packaged {root}/dist/mutation-0.1.0-linux-x86_64\n"
            f"$ {parent}/rawDAWg/target/release/rawdawg --version\n"
            "test result: ok. 10 passed; 0 failed\n"
        )
        out = scrub_evidence.scrub(text)
        self.assertNotIn(root, out)
        self.assertNotIn(parent + os.sep, out)
        self.assertIn("(<repo>/crates/core)", out)
        self.assertIn("packaged <repo>/dist/mutation-0.1.0-linux-x86_64", out)
        self.assertIn("$ <sibling:rawDAWg>/target/release/rawdawg --version", out)
        self.assertIn("test result: ok. 10 passed; 0 failed", out)
        self.assertEqual(scrub_evidence.scrub(out), out, "scrubbing is idempotent")

    def test_both_windows_spellings_of_a_directory_are_replaced(self):
        # A foreign layout, so that this runs on every system: a Windows checkout whose logs name
        # the same directories with backslashes, with forward slashes and with both.
        text = (
            "   Compiling x (D:\\a\\mutation\\mutation\\crates\\x)\n"
            "packaged D:/a/mutation/mutation/dist/p\n"
            "$ D:\\a\\mutation/rawDAWg/target/release/rawdawg --version\n"
            "$ D:\\a\\mutation\\attractor\\target\\x.exe\n"
            "scratch C:\\Users\\runner\\AppData\\Local\\Temp\\x and C:/Users/runner/x\n"
        )
        out = scrub_evidence.scrub(text, root="D:\\a\\mutation\\mutation", home="C:\\Users\\runner", windows=True)
        self.assertEqual(
            out,
            "   Compiling x (<repo>\\crates\\x)\n"
            "packaged <repo>/dist/p\n"
            "$ <sibling:rawDAWg>/target/release/rawdawg --version\n"
            "$ <sibling:attractor>\\target\\x.exe\n"
            "scratch ~\\AppData\\Local\\Temp\\x and ~/x\n",
        )
        # The same text is left alone by a POSIX layout that shares none of those directories.
        self.assertEqual(scrub_evidence.scrub(text, root="/srv/build/mutation", home="/srv/home", windows=False), text)

    def test_a_file_outside_the_repository_is_named_without_its_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(scrub_evidence.shown(Path(tmp) / "log.txt"), "log.txt")
        self.assertEqual(scrub_evidence.shown(ROOT / "docs" / "verification" / "bench.md"), "docs/verification/bench.md")

    def test_check_mode_fails_on_a_file_with_a_local_path_and_changes_nothing(self):
        with tempfile.TemporaryDirectory() as tmp:
            dirty = Path(tmp) / "log.txt"
            dirty.write_text(f"Compiling x ({ROOT}/crates/x)\n", encoding="utf-8")
            before = dirty.read_bytes()
            self.assertEqual(scrub_evidence.main(["--check", str(dirty)]), 1)
            self.assertEqual(dirty.read_bytes(), before)
            self.assertEqual(scrub_evidence.main([str(dirty)]), 0)
            self.assertEqual(scrub_evidence.main(["--check", str(dirty)]), 0)
            self.assertEqual(dirty.read_text(encoding="utf-8"), "Compiling x (<repo>/crates/x)\n")


class PackagePayload(unittest.TestCase):
    """The payload check of the real tool (`cargo xtask abi-smoke --package`), on stand-in packages:
    the right layout with files that are not plugins. No plugin is built or loaded: an intact
    stand-in passes the payload check (exit code 3 is "not exactly the payload") and is then
    refused as a CLAP binary (exit code 4); every deviation must already fail as a payload."""

    @classmethod
    def setUpClass(cls):
        cls.version = workspace_version()
        cls.name = f"mutation-{cls.version}-{PLATFORM}-x86_64"
        built = xtask("abi-smoke")
        if built.returncode != 2:
            raise AssertionError("`cargo xtask abi-smoke` without arguments must be a usage error (exit 2): " + built.stdout + built.stderr)

    def package(self, name=None):
        import hashlib

        directory = Path(tempfile.mkdtemp(prefix="mut-payload-test-")) / (name or self.name)
        self.addCleanup(shutil.rmtree, directory.parent, True)
        sums = []
        for rel in PAYLOAD:
            path = directory / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(f"stand-in for {rel}\n".encode("utf-8"))
            sums.append(f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {rel}\n")
        (directory / "SHA256SUMS").write_text("".join(sums), encoding="utf-8", newline="\n")
        return directory

    def smoke(self, directory, version=None):
        return xtask("abi-smoke", "--package", str(directory), "--expect-version", version or self.version)

    def test_an_intact_payload_passes_the_payload_check_and_is_then_refused_as_a_plugin(self):
        p = self.smoke(self.package())
        self.assertEqual(p.returncode, 4, "a stand-in with the exact payload must get past the payload check and fail as a CLAP binary: " + p.stdout + p.stderr)
        self.assertIn("exactly the payload, every checksum matches", p.stdout)
        self.assertNotIn("ABI smoke test passed", p.stdout)

    def test_a_wrong_version_is_refused(self):
        p = self.smoke(self.package(), "9.9.9")
        self.assertEqual(p.returncode, 3, p.stdout + p.stderr)
        self.assertIn("expected `mutation-9.9.9-", p.stderr)
        other = self.smoke(self.package(f"mutation-0.0.0-{PLATFORM}-x86_64"))
        self.assertEqual(other.returncode, 3, "a folder named for another version: " + other.stdout + other.stderr)

    def test_missing_extra_and_altered_files_are_refused(self):
        def expect(mutate, needle):
            directory = self.package()
            mutate(directory)
            p = self.smoke(directory)
            self.assertEqual(p.returncode, 3, f"{needle}: exit code {p.returncode}: {p.stdout}{p.stderr}")
            self.assertIn(needle, p.stderr)
            self.assertNotIn("every checksum matches", p.stdout)

        expect(lambda d: (d / "LICENSE").unlink(), "LICENSE is missing")
        expect(lambda d: (d / "Mutation.clap").unlink(), "Mutation.clap is missing")
        expect(lambda d: (d / VST3_BINARY).unlink(), "is missing")
        expect(lambda d: (d / "opengl32.dll").write_bytes(b"not part of the product"), "unexpected file in the package: opengl32.dll")
        expect(lambda d: (d / "Mutation.vst3" / "Contents" / "Resources").mkdir() or (d / "Mutation.vst3" / "Contents" / "Resources" / "x.json").write_bytes(b"{}"), "unexpected file")
        expect(lambda d: (d / "Mutation.clap").write_bytes(b"altered after the checksums were written"), "checksum mismatch")
        expect(lambda d: (d / "INSTALL.txt").write_bytes(b""), "checksum mismatch")

    def test_a_corrupted_or_incomplete_checksum_list_is_refused(self):
        def expect(edit, needle):
            directory = self.package()
            sums = directory / "SHA256SUMS"
            text = edit(sums.read_text(encoding="utf-8"))
            if text is None:
                sums.unlink()
            else:
                sums.write_text(text, encoding="utf-8", newline="\n")
            p = self.smoke(directory)
            self.assertEqual(p.returncode, 3, f"{needle}: exit code {p.returncode}: {p.stdout}{p.stderr}")
            self.assertIn(needle, p.stderr)

        flip = lambda text: ("0" if text[0] != "0" else "1") + text[1:]  # noqa: E731
        expect(flip, "checksum mismatch")
        expect(lambda text: "".join(line for line in text.splitlines(True) if not line.rstrip().endswith("LICENSE")), "SHA256SUMS lists")
        expect(lambda text: text + "0" * 64 + "  extra.bin\n", "SHA256SUMS lists")
        expect(lambda text: text + "0" * 64 + "  ../escape\n", "malformed line")
        expect(lambda text: "not a checksum file\n", "malformed line")
        expect(lambda text: text.replace("  ", " ", 1), "malformed line")
        expect(lambda text: "", "SHA256SUMS lists")
        expect(lambda text: None, "SHA256SUMS")

    def test_install_refuses_a_package_that_does_not_verify(self):
        directory = self.package()
        destination = directory.parent / "installed"
        (directory / "Mutation.clap").write_bytes(b"altered")
        p = xtask("install", "--from", str(directory), "--clap-dir", str(destination / "clap"), "--vst3-dir", str(destination / "vst3"), "--force")
        self.assertEqual(p.returncode, 1, p.stdout + p.stderr)
        self.assertIn("checksum mismatch", p.stderr)
        self.assertFalse(destination.exists(), "nothing was written")


class PackageExpectations(unittest.TestCase):
    """Needs a built package (`--package`): wrong expectations about a real package must fail."""

    @classmethod
    def setUpClass(cls):
        cls.version = workspace_version()
        cls.package = PACKAGE_ROOT / f"mutation-{cls.version}-{PLATFORM}-x86_64"
        if not cls.package.is_dir():
            # Asked for with `--package`: a missing package is a failure, never a skip.
            raise AssertionError(f"{cls.package} does not exist (run `cargo xtask package` first)")

    def smoke(self, package, version):
        return xtask("abi-smoke", "--package", str(package), "--expect-version", version)

    def test_the_real_package_passes_and_wrong_expectations_fail(self):
        good = self.smoke(self.package, self.version)
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        self.assertIn("ABI smoke test passed", good.stdout)
        self.assertIn("bit-identical to the engine", good.stdout)
        wrong = self.smoke(self.package, "9.9.9")
        self.assertEqual(wrong.returncode, 3, "a package of another version must fail as a package (exit code 3): " + wrong.stdout + wrong.stderr)
        # No package, no files: a usage error, with its own code.
        nothing = xtask("abi-smoke")
        self.assertEqual(nothing.returncode, 2, nothing.stdout + nothing.stderr)

    def test_the_version_the_binaries_report_is_checked_not_only_the_folder_name(self):
        # Without `--package` there is no folder name to compare: only what each plugin says about itself.
        def files(version):
            return xtask("abi-smoke", "--clap", str(self.package / "Mutation.clap"), "--vst3", str(self.package / "Mutation.vst3"), "--expect-version", version)

        good = files(self.version)
        self.assertEqual(good.returncode, 0, good.stdout + good.stderr)
        wrong = files("9.9.9")
        self.assertNotEqual(wrong.returncode, 0, "binaries of another version passed")
        self.assertIn("reports version", wrong.stdout + wrong.stderr)
        self.assertIn("expected 9.9.9", wrong.stdout + wrong.stderr)
        # Each format on its own, so neither check hides behind the other.
        for flag, name, code in (("--clap", "Mutation.clap", 4), ("--vst3", "Mutation.vst3", 5)):
            one = xtask("abi-smoke", flag, str(self.package / name), "--expect-version", "9.9.9")
            self.assertEqual(one.returncode, code, f"{name} of another version: exit code {one.returncode}, expected {code}")
            self.assertIn("reports version", one.stdout + one.stderr, name)

    def test_tampered_copies_fail(self):
        with tempfile.TemporaryDirectory() as d:
            for case in ("corrupt", "missing", "extra", "renamed"):
                copy = Path(d) / case / self.package.name
                shutil.copytree(self.package, copy)
                if case == "corrupt":
                    with open(copy / "Mutation.clap", "ab") as f:
                        f.write(b"x")
                elif case == "missing":
                    (copy / "LICENSE").unlink()
                elif case == "extra":
                    (copy / "opengl32.dll").write_bytes(b"not part of the product")
                else:
                    renamed = copy.with_name(f"mutation-0.0.0-{PLATFORM}-x86_64")
                    copy.rename(renamed)
                    copy = renamed
                p = self.smoke(copy, self.version)
                self.assertEqual(p.returncode, 3, f"a {case} package: exit code {p.returncode}, expected 3 (not exactly the payload): {p.stdout}{p.stderr}")
                self.assertNotIn("ABI smoke test passed", p.stdout)

    def test_the_package_installs_only_where_told_and_never_over_an_existing_plugin(self):
        with tempfile.TemporaryDirectory() as d:
            where = ["--clap-dir", str(Path(d) / "clap"), "--vst3-dir", str(Path(d) / "vst3")]
            first = xtask("install", "--from", str(self.package), *where)
            self.assertEqual(first.returncode, 0, first.stdout + first.stderr)
            self.assertTrue((Path(d) / "clap" / "Mutation.clap").is_file())
            self.assertTrue((Path(d) / "vst3" / VST3_BINARY).is_file())
            again = xtask("install", "--from", str(self.package), *where)
            self.assertEqual(again.returncode, 1, "a second install without --force must refuse")
            self.assertIn("already exists", again.stderr)
            self.assertEqual(xtask("install", "--from", str(self.package), *where, "--force").returncode, 0)
            # What was installed is what was packaged.
            smoke = xtask("abi-smoke", "--clap", str(Path(d) / "clap" / "Mutation.clap"), "--vst3", str(Path(d) / "vst3" / "Mutation.vst3"), "--expect-version", self.version)
            self.assertEqual(smoke.returncode, 0, smoke.stdout + smoke.stderr)


if __name__ == "__main__":
    with_package = "--package" in sys.argv
    argv = [a for a in sys.argv if a != "--package"]
    if "--package-root" in argv:
        at = argv.index("--package-root")
        if at + 1 >= len(argv):
            sys.exit("--package-root needs a directory")
        PACKAGE_ROOT = Path(argv[at + 1]).resolve()
        del argv[at : at + 2]
    if not with_package:
        del PackageExpectations
    unittest.main(argv=argv, verbosity=1)
