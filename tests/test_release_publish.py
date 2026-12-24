#!/usr/bin/env python3
#MISE description="Test release publication against local Git history and mocked GitHub"

import copy
import hashlib
import importlib.util
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch
from zipfile import ZipFile

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("release_publish", ROOT / "mise-tasks/release/publish.py")
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)

REPO = "example/nina"
HEAD_REPO = {"id": 7, "full_name": REPO}
BOT = {"login": "github-actions[bot]", "type": "Bot", "id": 41898282}
CHECKS = ["Resolve target revision", "Replay / offline CLI"]


class CandidateGitHub(release.GitHub):
    def __init__(self, base="a" * 40, head="b" * 40, merged="c" * 40):
        super().__init__(REPO)
        self.head, self.merged = head, merged
        self.pr = {
            "number": 19, "user": BOT.copy(), "state": "closed", "merged": True, "draft": False,
            "merge_commit_sha": merged, "merged_at": "2026-01-03T00:00:00Z", "merged_by": {"id": 42, "type": "User"},
            "head": {"sha": head, "ref": "automation/nina-release-preview", "repo": HEAD_REPO.copy()},
            "base": {"ref": "main", "repo": HEAD_REPO.copy()}, "labels": [{"name": "automation:release"}],
            "title": "Release v0.0.0-rc1",
            "body": f"""<!-- nina-release-candidate:v1 0.0.0-rc1 -->
# Release v0.0.0-rc1

**Merge only after the current candidate checks pass.**

Proposed version: **0.0.0-rc1**
Baseline: `BASELINE` (v0.1.0)
History through the baseline is excluded prehistory.
Main: `{base}`

## Breaking

None.

## Feature

None.

## Fix

- Fix display ([#12](https://github.com/example/nina/pull/12))

## Audit (not release notes)

None.

## Unclassified first-parent commits

None.
""",
        }
        self.summary = copy.deepcopy(self.pr)
        self.runs = [{"id": 91, "run_number": 14, "run_attempt": 1, "path": ".github/workflows/targets.yml",
                      "event": "pull_request", "head_sha": head, "head_branch": "automation/nina-release-preview",
                      "status": "completed", "conclusion": "success", "repository": HEAD_REPO,
                      "head_repository": HEAD_REPO}]
        self.jobs = [{"name": name, "status": "completed", "conclusion": "success", "run_id": 91, "run_attempt": 1,
                      "head_sha": head, "completed_at": "2026-01-02T00:00:00Z"} for name in CHECKS]

    def api(self, path, *, paginate=False):
        match path, paginate:
            case path, True if path == f"commits/{self.merged}/pulls?per_page=100":
                return [[self.summary]]
            case "pulls/19", False:
                return self.pr
            case path, True if path == f"actions/workflows/targets.yml/runs?event=pull_request&head_sha={self.head}&per_page=100":
                return [{"workflow_runs": self.runs}]
            case "actions/runs/91/jobs?filter=all&per_page=100", True:
                return [{"jobs": self.jobs[:2]}, {"jobs": self.jobs[2:]}]
            case _:
                raise AssertionError(f"Unexpected API call: {path}")

    def authorize(self):
        return release.authorize(self, self.merged, 7, "42,43")


class AuthorizationTests(unittest.TestCase):
    def test_disabled_or_untrusted_event_cannot_reach_github(self):
        enabled = {"NINA_RELEASE_ENABLED": "true", "GITHUB_EVENT_NAME": "push",
                   "GITHUB_REF": "refs/heads/main", "GITHUB_REF_PROTECTED": "true"}
        for key, value in (("NINA_RELEASE_ENABLED", "TRUE"), ("GITHUB_EVENT_NAME", "pull_request"),
                           ("GITHUB_REF", "refs/heads/topic"), ("GITHUB_REF_PROTECTED", "false")):
            with self.subTest(key=key), patch.dict(os.environ, {**enabled, key: value}, clear=True), \
                    patch.object(sys, "argv", ["publish.py", "--authorize-build"]), \
                    patch.object(release, "GitHub", side_effect=AssertionError("GitHub should not be queried")):
                with self.assertRaises(ValueError):
                    release.main()

    def test_candidate_requires_latest_replay_result(self):
        gh = CandidateGitHub()
        gh.runs[0]["run_attempt"] = 2
        original = gh.jobs[1]
        retry = dict(original, run_attempt=2)
        original["conclusion"] = "failure"
        gh.jobs.insert(0, retry)
        with patch.object(release, "verify_history", return_value={}):
            attempts = gh.authorize()["candidate_checks"]["jobs"]
            self.assertEqual(attempts["Replay / offline CLI"], 2)
            retry["conclusion"] = "failure"
            original["conclusion"] = "success"
            with self.assertRaisesRegex(ValueError, "did not succeed"):
                gh.authorize()

    def test_ordinary_pr_cannot_publish_with_label(self):
        for field in ("author", "fork", "branch"):
            with self.subTest(field=field):
                gh = CandidateGitHub()
                if field == "author":
                    gh.summary["user"]["id"] = 92
                elif field == "fork":
                    gh.summary["head"]["repo"]["full_name"] = "fork/nina"
                else:
                    gh.summary["head"]["ref"] = "ordinary-fix"
                with patch.object(release, "verify_history", side_effect=AssertionError("Git should not run")):
                    self.assertIsNone(gh.authorize())

    def test_rejects_bad_live_pr_or_target_evidence(self):
        for case in ("unapproved", "draft", "wrong squash", "wrong workflow", "manual run", "stale job", "failed target",
                     "skipped target", "missing target", "duplicate target", "late check", "newer failed run"):
            with self.subTest(case=case):
                gh = CandidateGitHub()
                match case:
                    case "unapproved": gh.pr["merged_by"]["id"] = 99
                    case "draft": gh.pr["draft"] = True
                    case "wrong squash": gh.pr["merge_commit_sha"] = "d" * 40
                    case "wrong workflow": gh.runs[0]["path"] = ".github/workflows/other.yml"
                    case "manual run": gh.runs[0]["event"] = "workflow_dispatch"
                    case "stale job": gh.jobs[1]["head_sha"] = "a" * 40
                    case "failed target": gh.jobs[1]["conclusion"] = "failure"
                    case "skipped target": gh.jobs[1]["conclusion"] = "skipped"
                    case "missing target": del gh.jobs[1]
                    case "duplicate target": gh.jobs.append(gh.jobs[1])
                    case "late check": gh.jobs[1]["completed_at"] = "2026-01-04T00:00:00Z"
                    case "newer failed run": gh.runs.append(dict(gh.runs[0], run_number=15, conclusion="failure"))
                with patch.object(release, "verify_history", side_effect=AssertionError("Git should not run")):
                    with self.assertRaises(ValueError):
                        gh.authorize()

    def test_real_candidate_verifier_binds_reviewed_pr_to_squash(self):
        with tempfile.TemporaryDirectory(prefix="nina-publication-test-") as temp:
            root = Path(temp)
            repo = root / "checkout"
            repo.mkdir()

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, text=True, stderr=subprocess.PIPE).strip()

            git("init", "-b", "main")
            git("config", "user.name", "Release Test")
            git("config", "user.email", "test@example.com")
            git("config", "commit.gpgSign", "false")
            git("config", "core.hooksPath", os.devnull)
            manifest = '[workspace]\nmembers = ["nina"]\n\n[workspace.package]\nversion = "{}"\n'
            lock = 'version = 4\n\n[[package]]\nname = "nina"\nversion = "{}"\n'
            (repo / "nina").mkdir()
            (repo / "nina/Cargo.toml").write_text('[package]\nname = "nina"\nversion.workspace = true\n')
            (repo / "Cargo.toml").write_text(manifest.format("0.1.0"))
            (repo / "Cargo.lock").write_text(lock.format("0.1.0"))
            git("add", ".")
            git("commit", "-m", "Baseline")
            baseline = git("rev-parse", "HEAD")
            git("commit", "--allow-empty", "-m", "Reviewed fix")
            base = git("rev-parse", "HEAD")
            git("notes", "--ref=refs/notes/nina-release", "add", "-m",
                '{"number":12,"title":"Fix display","kind":"fix","migration":""}', base)
            body = CandidateGitHub(base).pr["body"].replace("BASELINE", baseline)
            (repo / ".github").mkdir()
            (repo / ".github/nina-release.md").write_text(body)
            (repo / "Cargo.toml").write_text(manifest.format("0.0.0-rc1"))
            (repo / "Cargo.lock").write_text(lock.format("0.0.0-rc1"))
            git("add", ".")
            git("commit", "-m", "Candidate")
            head = git("rev-parse", "HEAD")
            merged = git("commit-tree", "HEAD^{tree}", "-p", base, "-m", "Squash candidate")
            gh = CandidateGitHub(base, head, merged)
            gh.pr["body"] = body
            git("init", "--bare", str(root / "origin.git"))
            git("remote", "add", "origin", str(root / "origin.git"))
            git("push", "origin", f"{merged}:refs/heads/main", f"{head}:refs/pull/19/head", "refs/notes/nina-release")
            # Run the production Mise task and its actual Nushell implementation, not a verifier double.
            # The nested checkout cannot rely on system Nu or the parent task's PATH.
            version = tomllib.loads((ROOT / "mise.toml").read_text())["tools"]["nushell"]
            (repo / "mise.toml").write_text(f'[tools]\nnushell = "{version}"\n')
            shutil.copytree(ROOT / "scripts", repo / "scripts")
            task_dir = repo / "mise-tasks/release"
            task_dir.mkdir(parents=True)
            shutil.copy2(ROOT / "mise-tasks/release/verify-candidate.nu", task_dir)
            saved = Path.cwd()
            try:
                os.chdir(repo)
                with patch.dict(os.environ, NINA_RELEASE_ENABLED="true", VAR_BASELINE=baseline,
                                VAR_VERSION="0.1.0", MISE_TRUSTED_CONFIG_PATHS=str(repo)):
                    proof = gh.authorize()
                    self.assertEqual(proof["version"], "0.0.0-rc1")
                    self.assertEqual(proof["commit"], merged)
                    self.assertIn("Fix display ([#12]", proof["public_notes"])
                    gh.pr["body"] += "Edited after merge."
                    with self.assertRaises(ValueError):
                        gh.authorize()
            finally:
                os.chdir(saved)


REVISION = "c" * 40
RUN = 209
TAG = "v0.0.0-rc1"
CHECK_CONTEXTS = ("nina/release-classification", "rust", "nushell", "Replay / offline CLI",
                  "Native / Linux", "Native / macOS", "Native / Windows")
MAIN_RULESET = {"id": 1, "name": "Protect main", "enforcement": "active", "target": "branch", "bypass_actors": [],
                "conditions": {"ref_name": {"include": ["~DEFAULT_BRANCH"], "exclude": []}},
                "rules": [{"type": "pull_request", "parameters": {"allowed_merge_methods": ["squash"],
                                                                  "required_review_thread_resolution": True}},
                          {"type": "required_status_checks",
                           "parameters": {"strict_required_status_checks_policy": True,
                                          "required_status_checks": [{"context": name, "integration_id": 15368}
                                                                     for name in CHECK_CONTEXTS]}}]}
TAG_RULESET = {"id": 2, "name": "Prevent release tag changes", "enforcement": "active",
               "target": "tag", "bypass_actors": [],
               "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
               "rules": [{"type": "update", "parameters": None}, {"type": "deletion", "parameters": None}]}
CREATION_RULESET = {"id": 3, "target": "tag", "enforcement": "active",
                    "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
                    "bypass_actors": [{"actor_type": "RepositoryRole", "actor_id": 5, "bypass_mode": "always"}],
                    "rules": [{"type": "creation"}]}


def protected_repository():
    return {rs["id"]: copy.deepcopy(rs) for rs in (MAIN_RULESET, TAG_RULESET, CREATION_RULESET)}


TRIPLES = {
    "nina-linux-x86_64.zip": "x86_64-unknown-linux-gnu",
    "nina-macos-aarch64.zip": "aarch64-apple-darwin",
    "nina-windows-x86_64.zip": "x86_64-pc-windows-msvc",
}
PUBLIC_FILES = {*TRIPLES, "SHA256SUMS", "provenance.json"}


class PublicationGitHub(release.GitHub):
    def __init__(self):
        super().__init__(REPO)
        self.tag = None
        self.release = None
        self.artifacts = []
        self.uploaded = {}
        self.public = {}
        self.starters = set()
        self.interrupt_upload = None
        self.edit_body_during_upload = False
        self.build = {"id": RUN, "path": ".github/workflows/release-publish.yml", "event": "push",
                      "repository": HEAD_REPO, "head_repository": HEAD_REPO, "head_branch": "main",
                      "head_sha": REVISION, "status": "completed", "conclusion": "success"}
        self.runs = [self.build]
        def job(name, *steps):
            return {"name": name, "run_id": RUN, "head_sha": REVISION, "status": "completed", "conclusion": "success",
                    "steps": [{"name": step, "conclusion": "success"} for step in steps]}

        self.gate = job("authorize")
        self.jobs = [self.gate, job("build / Resolve target revision"), job("build / Replay / offline CLI")]
        for os_name in ("Linux", "Windows", "macOS"):
            session = [] if os_name == "Linux" else ["Exercise native startup, editing and clean quit",
                       "Attach through Nvim's default server address and confirm quits without exit hooks"]
            self.jobs.append(job(f"build / Native / {os_name}", *session, "Build, extract and verify the native package",
                                 "Upload verified ZIP"))
        self.expected_files = PUBLIC_FILES.copy()
        self.rulesets = protected_repository()
        self.permission = "admin"

    def api(self, path, *, paginate=False):
        match path, paginate:
            case "actions/variables?per_page=100", True:
                return [{"variables": [{"name": "NINA_RELEASE_ENABLED", "value": "true"},
                                       {"name": "RELEASE_MERGER_IDS", "value": "42"}]}]
            case "branches/main", False:
                return {"protected": True, "commit": {"sha": "d" * 40}}
            case "immutable-releases", False:
                return {"enabled": True}
            case "rulesets?per_page=100", True:
                entries = [{"id": key} for key in self.rulesets]
                return [entries[:2], entries[2:]]
            case path, False if path.startswith("rulesets/"):
                return self.rulesets[int(path.removeprefix("rulesets/"))]
            case "collaborators/publisher/permission", False:
                return {"permission": self.permission, "role_name": self.permission}
            case path, True if path == (
                f"actions/workflows/release-publish.yml/runs?event=push&branch=main&head_sha={REVISION}&per_page=100"
            ):
                return [{"workflow_runs": self.runs}]
            case "actions/runs/209/jobs?per_page=100", True:
                return [{"jobs": self.jobs}]
            case "actions/runs/209/artifacts?per_page=100", True:
                return [{"artifacts": self.artifacts}]
            case "releases?per_page=100", True:
                return [[copy.deepcopy(self.release)] if self.release else []]
            case "git/matching-refs/tags/v0.0.0-rc1", False:
                return ([{"ref": f"refs/tags/{TAG}", "object": {"type": "commit", "sha": self.tag}}]
                        if self.tag else [])
            case "releases/77", False:
                return copy.deepcopy(self.release)
            case "releases/77/assets?per_page=100", True:
                completed = [{"name": name, "state": "uploaded", "size": len(data),
                              "digest": f"sha256:{hashlib.sha256(data).hexdigest()}"}
                             for name, data in self.uploaded.items()]
                return [completed + [{"name": name, "state": "starter", "size": 0, "digest": None}
                                     for name in self.starters]]
            case _:
                raise AssertionError(f"Unexpected API read: {path}")

    def write(self, method, path, payload):
        match method, path:
            case "POST", "git/refs" if self.tag is None:
                assert payload["ref"] == f"refs/tags/{TAG}"
                self.tag = payload["sha"]
                return payload
            case "POST", "releases" if self.release is None:
                assert payload["draft"] is True and self.tag == REVISION
                assert payload["prerelease"] is True
                self.release = {**payload, "id": 77, "author": {"id": 42, "type": "User"}}
            case "PATCH", "releases/77" if self.release["draft"] is True:
                assert payload["draft"] is False and set(self.uploaded) == self.expected_files
                assert payload["prerelease"] is True and payload["make_latest"] == "false"
                self.release["draft"] = False
                self.public = self.uploaded.copy()
            case _:
                raise AssertionError(f"Unexpected API mutation: {method} {path}")
        return copy.deepcopy(self.release)

    def upload(self, release_id, file):
        assert release_id == 77 and self.release["draft"] is True
        assert file.name not in self.uploaded and file.name not in self.starters
        if self.interrupt_upload == "starter":
            self.starters.add(file.name)
            raise OSError("GitHub 502 left an empty starter asset")
        self.uploaded[file.name] = file.read_bytes()
        if self.edit_body_during_upload:
            self.release["body"] += "\nEdited during upload."
        if self.interrupt_upload == "accepted":
            raise OSError("Connection lost after GitHub accepted the asset")


class PublicationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(prefix="nina-publication-test-")
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.assets = self.directory / "assets"
        self.assets.mkdir()
        self.gh = PublicationGitHub()
        self.proof = {"commit": REVISION, "version": "0.0.0-rc1", "candidate_head": "b" * 40,
                      "pull_request": 19, "public_notes": "## Fix\n\n- Fix display\n",
                      "candidate_checks": {"run_id": 91, "attempt": 1}}
        for index, name in enumerate(TRIPLES, 1):
            file = self.assets / name
            with ZipFile(file, "w") as archive:
                archive.writestr("bin/nina", f"Fixture for {name}")
            data = file.read_bytes()
            self.gh.artifacts.append({
                "id": 80 + index, "name": name, "expired": False, "size_in_bytes": len(data),
                "digest": f"sha256:{hashlib.sha256(data).hexdigest()}",
                "workflow_run": {"id": RUN, "head_sha": REVISION, "head_branch": "main",
                                 "repository_id": 7, "head_repository_id": 7},
            })

    def select(self):
        return release.select_artifacts(self.gh, REVISION, 7, RUN)

    def prepare(self):
        release.prepare_assets(self.directory, self.select(), self.proof, REPO, RUN)

    def publish(self):
        release.publish(self.gh, self.directory, self.proof, RUN, 42)

    def test_local_command_requires_owner_and_successful_protected_build_before_writing(self):
        def download(artifact_id, file):
            item, = [a for a in self.gh.artifacts if a["id"] == artifact_id]
            shutil.copyfile(self.assets / item["name"], file)

        def command(*args):
            return {("git", "status"): "", ("git", "remote"): "git@github.com:bugabinga/nina.git",
                    ("git", "branch"): "main", ("git", "rev-parse"): "d" * 40, ("git", "log"): REVISION,
                    ("gh", "user"): '{"id":42,"type":"User","login":"publisher"}',
                    ("gh", "repos/bugabinga/nina"): '{"id":7,"default_branch":"main"}'}[(args[0], args[-1] if args[0] == "gh" else args[1])]

        with patch.dict(os.environ, {}, clear=True), patch.object(sys, "argv", ["publish.py"]), \
                patch.object(release, "GitHub", return_value=self.gh), patch.object(release, "command", command), \
                patch.object(release, "authorize", return_value=self.proof), patch.object(self.gh, "download", download):
            with patch.dict(os.environ, GITHUB_ACTIONS="true"), self.assertRaisesRegex(ValueError, "locally"):
                release.main()
            with patch.object(release, "command", side_effect=lambda *a: '{"id":99,"type":"User"}'
                              if a[-1] == "user" else command(*a)), self.assertRaisesRegex(ValueError, "publisher"):
                release.main()
            for field, value in (("path", ".github/workflows/targets.yml"), ("event", "pull_request"),
                                 ("head_sha", "b" * 40), ("conclusion", "failure")):
                with self.subTest(field=field), patch.dict(self.gh.build, {field: value}), self.assertRaises(ValueError):
                    release.main()
            with patch.dict(self.gh.gate, conclusion="skipped"), self.assertRaisesRegex(ValueError, "authorized"):
                release.main()
            for runs in ([], [self.gh.build, dict(self.gh.build, id=RUN + 1)]):
                with patch.object(self.gh, "runs", runs), self.assertRaisesRegex(ValueError, "exactly one"):
                    release.main()
            with patch.object(sys, "argv", ["publish.py", str(RUN + 1)]), self.assertRaisesRegex(ValueError, "Run ID"):
                release.main()
            for cmd, value in (("branch", "topic"), ("branch", ""), ("status", "?? new"), ("rev-parse", REVISION)):
                with self.subTest(cmd=cmd, value=value), patch.object(
                    release, "command", side_effect=lambda *a: value if a[:2] == ("git", cmd) else command(*a)
                ), self.assertRaisesRegex(ValueError, "main|clean"):
                    release.main()
            with patch.object(release, "checked_main", side_effect=["d" * 40, "e" * 40]), \
                    self.assertRaisesRegex(ValueError, "changed during verification"):
                release.main()
            self.assertIsNone(self.gh.tag)
            with patch.object(release, "publish_manual", side_effect=ValueError("Pages unavailable")), \
                    self.assertRaisesRegex(SystemExit, "Release is public, but manual refresh failed"):
                release.main()
            self.assertEqual(set(self.gh.public), PUBLIC_FILES)
            with patch.object(release, "publish_manual") as refresh:
                release.main()
                refresh.assert_called_once()
            self.assertEqual(set(self.gh.public), PUBLIC_FILES)

    def test_manual_refresh_updates_only_help_and_never_rolls_back_a_newer_release(self):
        repo = self.directory / "local repository"
        repo.mkdir()
        original = release.command

        def local(*args, **kwargs):
            if args[0] == "git":
                kwargs.setdefault("cwd", repo)
                args = tuple(str(repo) if a == f"https://github.com/{REPO}.git" else a for a in args)
            return original(*args, **kwargs)

        local("git", "init", "-b", "main")
        local("git", "config", "user.name", "Fixture")
        local("git", "config", "user.email", "fixture@example.invalid")
        for name in ("mise-tasks/manual.py", "assets/brand/docs/seal.svg"):
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / name, repo / name)
        shutil.copytree(ROOT / "docs/manual", repo / "docs/manual")
        (repo / "Cargo.toml").write_text('[workspace.package]\nversion = "0.0.0-rc1"\n')
        local("git", "add", ".")
        local("git", "commit", "-m", "Release")
        proof = dict(self.proof, commit=local("git", "rev-parse", "HEAD").strip())
        local("git", "switch", "--orphan", "gh-pages")
        (repo / ".nojekyll").touch()
        (repo / "index.html").write_text("landing")
        local("git", "add", ".")
        local("git", "commit", "-m", "Existing site")
        local("git", "switch", "main")

        def api(path, *, paginate=False):
            if path == "releases?per_page=100" and paginate:
                return [[{"tag_name": "v1.0.1", "draft": False, "prerelease": False},
                         {"tag_name": "v0.0.0-rc2", "draft": True, "prerelease": True}],
                        [{"tag_name": TAG, "draft": False, "prerelease": True}]]
            return {"pages": {"build_type": "legacy", "source": {"branch": "gh-pages", "path": "/"}},
                    "git/ref/heads/gh-pages": {"object": {"sha": local("git", "rev-parse", "gh-pages").strip()}}}[path]

        with patch.object(release, "command", local), patch.object(self.gh, "api", api):
            release.publish_manual(self.gh, self.directory, proof)
            self.assertIn("Version 0.0.0-rc1", local("git", "show", "gh-pages:help/index.html"))
            self.assertEqual(local("git", "show", "gh-pages:index.html"), "landing")
            published = local("git", "rev-parse", "gh-pages")
            release.publish_manual(self.gh, self.directory, proof)
            with self.assertRaisesRegex(ValueError, "newer release"):
                release.publish_manual(self.gh, self.directory, dict(proof, version="0.1.0"))
            self.assertEqual(local("git", "rev-parse", "gh-pages"), published)
            self.assertEqual(local("git", "status", "--porcelain"), "")

    def test_refuses_to_publish_without_up_to_date_protection_immutable_tags_or_admin(self):
        def command(*args):
            return {("git", "status"): "", ("git", "remote"): "git@github.com:bugabinga/nina.git",
                    ("git", "branch"): "main", ("git", "rev-parse"): "d" * 40, ("git", "log"): REVISION,
                    ("gh", "user"): '{"id":42,"type":"User","login":"publisher"}',
                    ("gh", "repos/bugabinga/nina"): '{"id":7,"default_branch":"main"}'}[(args[0], args[-1] if args[0] == "gh" else args[1])]

        def strict(value):
            self.gh.rulesets[1]["rules"][1]["parameters"]["strict_required_status_checks_policy"] = value

        cases = [
            ("up to date", lambda: strict(False)),
            ("refs/tags/v*", lambda: self.gh.rulesets[2]["rules"].pop()),
            ("refs/tags/v*", lambda: self.gh.rulesets[2]["conditions"]["ref_name"].update({"include": ["refs/main/*"]})),
            ("refs/tags/v*", lambda: self.gh.rulesets[2].update({"enforcement": "disabled"})),
            ("administrator", lambda: setattr(self.gh, "permission", "write")),
            ("creation restriction", lambda: self.gh.rulesets.pop(3)),
            ("creation restriction", lambda: self.gh.rulesets[3]["bypass_actors"][0].update(actor_id=2)),
            ("creation restriction", lambda: self.gh.rulesets[3]["bypass_actors"].append({"actor_type": "Team"})),
            ("without bypass", lambda: self.gh.rulesets[2].pop("bypass_actors")),
            ("without bypass", lambda: self.gh.rulesets[2].update(bypass_actors=CREATION_RULESET["bypass_actors"])),
            ("without bypass", lambda: self.gh.rulesets[2]["conditions"]["ref_name"].update(include=["refs/tags/v0.0.0"])),
            ("without bypass", lambda: self.gh.rulesets[2]["conditions"]["ref_name"].update(exclude=["refs/tags/v0.0.0-rc1"])),
            ("squash-only", lambda: self.gh.rulesets[1]["rules"][0]["parameters"]["allowed_merge_methods"].append("merge")),
            ("resolved review", lambda: self.gh.rulesets[1]["rules"][0]["parameters"].pop("required_review_thread_resolution")),
            ("GitHub Actions", lambda: self.gh.rulesets[1]["rules"][1]["parameters"]["required_status_checks"].pop()),
            ("GitHub Actions", lambda: self.gh.rulesets[1]["rules"][1]["parameters"]["required_status_checks"][0].update(integration_id=7)),
        ]
        for message, break_setting in cases:
            with self.subTest(message=message):
                self.gh.rulesets = protected_repository()
                self.gh.permission = "admin"
                break_setting()
                with patch.dict(os.environ, {}, clear=True), patch.object(sys, "argv", ["publish.py"]), \
                        patch.object(release, "GitHub", return_value=self.gh), patch.object(release, "command", command), \
                        self.assertRaisesRegex(ValueError, message):
                    release.main()
                self.assertIsNone(self.gh.tag)
        # The documented configuration passes only when main is the default branch.
        self.gh.rulesets = protected_repository()
        self.gh.permission = "admin"
        with self.assertRaisesRegex(ValueError, "covering main"):
            release.verify_repository_settings(self.gh, "publisher", default_branch="other")
        release.verify_repository_settings(self.gh, "publisher", default_branch="main")

    def test_only_numbered_prereleases_can_create_tags(self):
        for version in ("1.0.2", "0.0.0", "0.0.0-rc0", "0.0.0-rc01", "0.0.0-rc.1"):
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, "prereleases"):
                self.proof["version"] = version
                self.publish()
            self.assertIsNone(self.gh.tag)

    def test_refuses_another_publishers_draft(self):
        self.prepare()
        self.gh.interrupt_upload = "accepted"
        with self.assertRaises(OSError):
            self.publish()
        self.gh.release["author"]["id"] = 99
        with self.assertRaisesRegex(ValueError, "metadata differs"):
            self.publish()
        self.assertFalse(self.gh.public)

    def test_linux_only_release_names_missing_platforms_and_binds_checksums(self):
        for job in self.gh.jobs[-2:]:
            job.update(conclusion="cancelled", steps=[])
        for artifact in self.gh.artifacts[1:]:
            (self.assets / artifact["name"]).unlink()
            self.gh.expected_files.remove(artifact["name"])
        self.gh.artifacts = self.gh.artifacts[:1]
        self.prepare()
        self.publish()
        self.publish()
        self.assertIn("Unavailable for this prerelease: macOS, Windows.", self.gh.release["body"])
        self.assertEqual(set(self.gh.public), {"nina-linux-x86_64.zip", "SHA256SUMS", "provenance.json"})
        self.assertEqual(len(self.gh.public["SHA256SUMS"].splitlines()), 1)
        self.assertEqual(list(release.read_json(self.assets / "provenance.json")["packages"]), ["nina-linux-x86_64.zip"])

    def test_rc1_requires_the_original_split_windows_jobs_and_unallocated_mac(self):
        def job(name, steps, result="success"):
            return dict(self.gh.gate, name=f"build / {name}", steps=steps, conclusion=result)

        windows = self.gh.jobs[4]["steps"]
        mac = job("Session + Package / macOS", [], "cancelled")
        session = job("Session / Windows", windows[:2])
        self.gh.jobs[3:] = [mac, session, job("Package / Windows", windows[2:]),
                            job("Package / Linux", windows[2:])]
        self.gh.artifacts.pop(1)
        self.gh.build["conclusion"] = "failure"
        with self.assertRaises(ValueError):
            release.verified_build(self.gh, REVISION, 7)
        with patch.object(release, "RC1", (RUN, REVISION)):
            self.assertEqual(release.verified_build(self.gh, REVISION, 7), RUN)
            self.assertEqual(set(self.select()), {"nina-linux-x86_64.zip", "nina-windows-x86_64.zip"})
            for item, change in [(session, {"conclusion": "skipped"}), (mac, {"steps": windows}),
                                 (mac, {"conclusion": "failure"})]:
                with patch.dict(item, change), self.assertRaisesRegex(ValueError, "RC1"):
                    self.select()

    def test_no_package_without_native_evidence(self):
        for job in self.gh.jobs:
            for field, value in (("conclusion", "failure"), ("head_sha", "a" * 40), ("run_id", RUN + 1)):
                with self.subTest(job=job["name"], field=field), patch.dict(job, {field: value}), self.assertRaises(ValueError):
                    self.select()
            for step in job["steps"]:
                with self.subTest(step=step["name"]), patch.dict(step, conclusion="skipped"), self.assertRaises(ValueError):
                    self.select()
        with patch.object(self.gh, "artifacts", self.gh.artifacts[1:]), \
                patch.dict(self.gh.jobs[3], conclusion="failure"), self.assertRaisesRegex(ValueError, "Linux"):
            self.select()

    def test_artifacts_cannot_come_from_another_run_commit_or_repository(self):
        for field, value in (("id", RUN + 1), ("head_sha", "b" * 40), ("head_repository_id", 8)):
            with self.subTest(field=field):
                run = self.gh.artifacts[0]["workflow_run"]
                with patch.dict(run, {field: value}):
                    with self.assertRaisesRegex(ValueError, "not bound"):
                        self.select()

    def test_rejects_missing_duplicate_or_tampered_packages_before_any_mutation(self):
        artifacts = self.gh.artifacts
        for replacement in (artifacts[:-1], [artifacts[0], artifacts[0], artifacts[2]]):
            with patch.object(self.gh, "artifacts", replacement):
                with self.assertRaises(ValueError):
                    self.select()
        file = self.assets / next(iter(TRIPLES))
        data = bytearray(file.read_bytes())
        data[8] ^= 1  # Same length and still a ZIP, but no longer the uploaded bytes.
        file.write_bytes(data)
        with self.assertRaisesRegex(ValueError, "failed digest"):
            self.prepare()
        self.assertIsNone(self.gh.tag)
        self.assertFalse(self.gh.public)

    def test_retries_after_lost_upload_response_without_exposing_partial_draft(self):
        self.prepare()
        self.gh.interrupt_upload = "accepted"
        with self.assertRaises(OSError):
            self.publish()
        self.assertEqual(self.gh.tag, REVISION)
        self.assertTrue(self.gh.release["draft"])
        self.assertFalse(self.gh.public)
        self.assertEqual(len(self.gh.uploaded), 1)
        self.gh.interrupt_upload = None
        self.publish()
        self.publish()  # A retry after an accepted publish response cannot modify the public release.
        self.assertEqual(set(self.gh.public), PUBLIC_FILES)
        hashes = "".join(f"{hashlib.sha256(self.gh.public[name]).hexdigest()}  {name}\n" for name in sorted(TRIPLES))
        self.assertEqual(self.gh.public["SHA256SUMS"].decode(), hashes)
        provenance = release.read_json(self.assets / "provenance.json")
        self.assertEqual(provenance["source_commit"], REVISION)
        self.assertEqual(provenance["build"]["run_id"], RUN)
        self.assertEqual({name: p["target"] for name, p in provenance["packages"].items()}, TRIPLES)

    def test_starter_blocks_publication_until_maintainer_removes_the_empty_placeholder(self):
        self.prepare()
        self.gh.interrupt_upload = "accepted"
        with self.assertRaises(OSError):
            self.publish()
        previous = self.gh.uploaded.copy()
        self.gh.interrupt_upload = "starter"
        with self.assertRaises(OSError):
            self.publish()
        placeholder, = self.gh.starters
        self.gh.interrupt_upload = None
        with self.assertRaisesRegex(ValueError, "starter asset requires maintainer inspection"):
            self.publish()
        self.assertEqual(self.gh.starters, {placeholder})
        self.assertEqual(self.gh.uploaded, previous)
        self.assertTrue(self.gh.release["draft"])
        self.assertFalse(self.gh.public)
        self.gh.starters.remove(placeholder)  # Simulate the documented manual operation, never CI deletion.
        self.publish()
        self.assertEqual(set(self.gh.public), PUBLIC_FILES)
        self.assertEqual({name: self.gh.public[name] for name in previous}, previous)

    def test_rejects_draft_edited_while_uploading(self):
        self.prepare()
        self.gh.edit_body_during_upload = True
        with self.assertRaisesRegex(ValueError, "Release metadata differs"):
            self.publish()
        self.assertEqual(set(self.gh.uploaded), PUBLIC_FILES)
        self.assertTrue(self.gh.release["draft"])
        self.assertFalse(self.gh.public)

    def test_conflicts_never_retag_replace_assets_or_publish(self):
        self.prepare()
        self.gh.tag = "d" * 40
        with self.assertRaisesRegex(ValueError, "does not directly tag"):
            self.publish()
        self.assertIsNone(self.gh.release)
        self.gh.tag = None
        self.gh.interrupt_upload = "accepted"
        with self.assertRaises(OSError):
            self.publish()
        name = next(iter(self.gh.uploaded))
        self.gh.uploaded[name] = b"conflicting bytes"
        with self.assertRaisesRegex(ValueError, "refusing to replace"):
            self.publish()
        self.assertEqual(self.gh.uploaded, {name: b"conflicting bytes"})
        self.assertFalse(self.gh.public)


if __name__ == "__main__":
    unittest.main()
