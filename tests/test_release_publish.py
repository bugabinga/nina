#!/usr/bin/env python3
#MISE description="Test release publication against local Git history and mocked GitHub"

import copy
import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("release_publish", ROOT / "scripts/release-publish.py")
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)

REPO = "example/nina"
HEAD_REPO = {"id": 7, "full_name": REPO}
BOT = {"login": "github-actions[bot]", "type": "Bot", "id": 41898282}
CHECKS = ["Resolve target revision", "Native / Linux", "Native / macOS", "Native / Windows", "Replay / offline CLI"]


class CandidateGitHub(release.GitHub):
    def __init__(self, base="a" * 40, head="b" * 40, merged="c" * 40):
        super().__init__(REPO)
        self.head, self.merged = head, merged
        self.pr = {
            "number": 19, "user": BOT.copy(), "state": "closed", "merged": True, "draft": False,
            "merge_commit_sha": merged, "merged_at": "2026-01-03T00:00:00Z", "merged_by": {"id": 42, "type": "User"},
            "head": {"sha": head, "ref": "automation/nina-release-preview", "repo": HEAD_REPO.copy()},
            "base": {"ref": "main", "repo": HEAD_REPO.copy()}, "labels": [{"name": "automation:release"}],
            "title": "Release v0.1.1",
            "body": f"""<!-- nina-release-candidate:v1 0.1.1 -->
# Release v0.1.1

**Merge only after the current candidate checks pass.**

Proposed version: **0.1.1**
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
        self.jobs = [{"name": name, "status": "completed", "conclusion": "success", "run_id": 91,
                      "head_sha": head, "completed_at": "2026-01-02T00:00:00Z"} for name in CHECKS]

    def api(self, path, *, paginate=False):
        match path, paginate:
            case path, True if path == f"commits/{self.merged}/pulls?per_page=100":
                return [[self.summary]]
            case "pulls/19", False:
                return self.pr
            case path, True if path == f"actions/workflows/targets.yml/runs?event=pull_request&head_sha={self.head}&per_page=100":
                return [{"workflow_runs": self.runs}]
            case "actions/runs/91/attempts/1/jobs?per_page=100", True:
                return [{"jobs": self.jobs[:2]}, {"jobs": self.jobs[2:]}]
            case _:
                raise AssertionError(f"Unexpected API call: {path}")

    def authorize(self):
        return release.authorize(self, self.merged, 7, "42,43")


class AuthorizationTests(unittest.TestCase):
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
        for case in ("unapproved", "draft", "wrong squash", "wrong workflow", "stale job", "failed target",
                     "skipped target", "missing target", "duplicate target", "late check", "newer failed run"):
            with self.subTest(case=case):
                gh = CandidateGitHub()
                match case:
                    case "unapproved": gh.pr["merged_by"]["id"] = 99
                    case "draft": gh.pr["draft"] = True
                    case "wrong squash": gh.pr["merge_commit_sha"] = "d" * 40
                    case "wrong workflow": gh.runs[0]["path"] = ".github/workflows/other.yml"
                    case "stale job": gh.jobs[2]["head_sha"] = "a" * 40
                    case "failed target": gh.jobs[2]["conclusion"] = "failure"
                    case "skipped target": gh.jobs[2]["conclusion"] = "skipped"
                    case "missing target": del gh.jobs[2]
                    case "duplicate target": gh.jobs.append(gh.jobs[2])
                    case "late check": gh.jobs[2]["completed_at"] = "2026-01-04T00:00:00Z"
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
            gh = CandidateGitHub(base)
            gh.pr["body"] = gh.pr["body"].replace("BASELINE", baseline)
            (repo / ".github").mkdir()
            (repo / ".github/nina-release.md").write_text(gh.pr["body"])
            (repo / "Cargo.toml").write_text(manifest.format("0.1.1"))
            (repo / "Cargo.lock").write_text(lock.format("0.1.1"))
            git("add", ".")
            git("commit", "-m", "Candidate")
            head = git("rev-parse", "HEAD")
            merged = git("commit-tree", "HEAD^{tree}", "-p", base, "-m", "Squash candidate")
            gh2 = CandidateGitHub(base, head, merged)
            gh2.pr["body"] = gh.pr["body"]
            git("init", "--bare", str(root / "origin.git"))
            git("remote", "add", "origin", str(root / "origin.git"))
            git("push", "origin", f"{merged}:refs/heads/main", f"{head}:refs/pull/19/head", "refs/notes/nina-release")
            # Run the production Mise task and its actual Nushell implementation, not a verifier double.
            (repo / "mise.toml").write_text("")
            shutil.copytree(ROOT / "scripts", repo / "scripts")
            task_dir = repo / "mise-tasks/release"
            task_dir.mkdir(parents=True)
            shutil.copy2(ROOT / "mise-tasks/release/verify-candidate.nu", task_dir)
            saved = Path.cwd()
            try:
                os.chdir(repo)
                with patch.dict(os.environ, NINA_RELEASE_ENABLED="true", VAR_BASELINE=baseline, VAR_VERSION="0.1.0"):
                    proof = gh2.authorize()
                    self.assertEqual(proof["version"], "0.1.1")
                    self.assertEqual(proof["commit"], merged)
                    self.assertIn("Fix display ([#12]", proof["public_notes"])
                    gh2.pr["body"] += "Edited after merge."
                    with self.assertRaises(ValueError):
                        gh2.authorize()
            finally:
                os.chdir(saved)


if __name__ == "__main__":
    unittest.main()
