#!/usr/bin/env python3
"""Verify and publish Nina releases from a protected main push."""

import argparse
import json
import os
import re
import subprocess
import tempfile
from datetime import datetime
from pathlib import Path


MANAGED_BRANCH = "automation/nina-release-preview"
BOT_ID = 41898282
TARGET_CHECKS = ("Replay / offline CLI", "Native / Linux", "Native / macOS", "Native / Windows")
TARGET_WORKFLOW = ".github/workflows/targets.yml"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def sha(value):
    require(isinstance(value, str) and re.fullmatch(r"[0-9a-f]{40}", value), "Expected a full commit SHA")
    return value


def identifier(value):
    require(type(value) is int and value > 0, "Expected a positive GitHub ID")
    return value


def command(*args, **kwargs):
    result = subprocess.run(args, capture_output=True, check=False, **kwargs)
    require(result.returncode == 0, f"{args[0]} {args[1]} failed (exit {result.returncode})")
    return result.stdout.decode("utf-8")


class GitHub:
    def __init__(self, repo):
        require(re.fullmatch(r"[\w.-]+/[\w.-]+", repo, re.ASCII), "Invalid repository")
        self.repo = repo

    def api(self, path, *, paginate=False):
        args = ["gh", "api", "--hostname", "github.com", f"repos/{self.repo}/{path}"]
        if paginate:
            args += ["--paginate", "--slurp"]
        return json.loads(command(*args))

    def list(self, path, key=None):
        sep = "&" if "?" in path else "?"
        pages = self.api(f"{path}{sep}per_page=100", paginate=True)
        return [item for page in pages for item in (page if key is None else page[key])]


def belongs_to_bot(pr, repo):
    return (pr["head"]["ref"] == MANAGED_BRANCH
            and (pr["head"].get("repo") or {}).get("full_name") == repo
            and pr["user"]["login"] == "github-actions[bot]"
            and pr["user"]["id"] == BOT_ID
            and pr["user"]["type"] == "Bot")


def time(value):
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    require(parsed.tzinfo is not None, "Missing timestamp timezone")
    return parsed


def verify_checks(gh, head, repo_id, merged_at):
    runs = gh.list(f"actions/workflows/targets.yml/runs?event=pull_request&head_sha={head}", "workflow_runs")
    require(runs, "No Targets PR workflow run for the reviewed head")
    run = max(runs, key=lambda it: identifier(it["run_number"]))
    require(run["path"] == TARGET_WORKFLOW and run["event"] == "pull_request"
            and run["head_sha"] == head and run["head_branch"] == MANAGED_BRANCH
            and run["repository"]["id"] == repo_id and run["head_repository"]["id"] == repo_id
            and run["status"] == "completed" and run["conclusion"] == "success",
            "Latest Targets PR run is not successful for the exact reviewed head")
    run_id = identifier(run["id"])
    attempt = identifier(run["run_attempt"])
    jobs = gh.list(f"actions/runs/{run_id}/attempts/{attempt}/jobs", "jobs")
    for name in TARGET_CHECKS:
        matches = [it for it in jobs if it["name"] == name]
        require(len(matches) == 1, f"Missing or ambiguous target check: {name}")
        job = matches[0]
        require(job["run_id"] == run_id and job["head_sha"] == head and job["status"] == "completed"
                and job["conclusion"] == "success" and time(job["completed_at"]) <= merged_at,
                f"Target check did not succeed on the reviewed head before merge: {name}")
    return {"run_id": run_id, "attempt": attempt}


def verify_history(gh, pr, merged):
    head = sha(pr["head"]["sha"])
    notes = "refs/notes/nina-release"
    command("git", "fetch", "--no-tags", "origin", "+refs/heads/main:refs/remotes/origin/main", f"+{notes}:{notes}")
    chain = command("git", "rev-list", "--first-parent", "refs/remotes/origin/main").splitlines()
    require(merged in chain, "Release commit is not on first-parent main history")
    base = sha(command("git", "rev-parse", f"{merged}^1").strip())
    command("git", "fetch", "--no-tags", "origin", f"refs/pull/{identifier(pr['number'])}/head")
    require(command("git", "rev-parse", "FETCH_HEAD").strip() == head, "Managed PR head does not match GitHub metadata")
    with tempfile.TemporaryDirectory(prefix="nina-release-pr-") as temp:
        pr_file = Path(temp) / "pr.json"
        pr_file.write_text(json.dumps(pr), encoding="utf-8")
        raw = command("mise", "run", "--skip-tools", "release:verify-candidate", base, head,
                      "--merged", merged, "--repo", gh.repo, "--pr-json", str(pr_file))
    return json.loads(raw)


def authorize(gh, merged, repo_id, allowed):
    prs = gh.list(f"commits/{merged}/pulls")
    managed = [p for p in prs if belongs_to_bot(p, gh.repo)]
    if not managed:
        return None
    require(len(managed) == 1, "Expected exactly one managed PR associated with the push")
    number = identifier(managed[0]["number"])
    pr = gh.api(f"pulls/{number}")
    require(pr["number"] == number and belongs_to_bot(pr, gh.repo)
            and pr["head"]["repo"]["id"] == repo_id and pr["base"]["repo"]["id"] == repo_id
            and pr["base"]["ref"] == "main" and pr["merged"] is True and pr["state"] == "closed"
            and pr["draft"] is False and pr["merge_commit_sha"] == merged,
            "Expected a ready managed PR merged to main at the pushed commit")
    require(re.fullmatch(r"[1-9][0-9]*(?:,[1-9][0-9]*)*", allowed), "Configure RELEASE_MERGER_IDS")
    merger = pr["merged_by"]
    require(merger["type"] == "User" and str(identifier(merger["id"])) in allowed.split(","),
            "Unapproved release merger")
    candidate_checks = verify_checks(gh, sha(pr["head"]["sha"]), repo_id, time(pr["merged_at"]))
    proof = verify_history(gh, pr, merged)
    return {**proof, "commit": merged, "candidate_head": pr["head"]["sha"], "pull_request": number,
            "candidate_checks": candidate_checks}


def write_json(path, obj):
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("stage", choices=["authorize"])
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    require(os.environ.get("NINA_RELEASE_ENABLED") == "true", "Release publication is disabled")
    require(os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == "refs/heads/main",
            "Release publication requires a main push")
    gh = GitHub(os.environ["GITHUB_REPOSITORY"])
    merged = sha(os.environ["GITHUB_SHA"])
    repo_id = identifier(int(os.environ["GITHUB_REPOSITORY_ID"]))
    proof = authorize(gh, merged, repo_id, os.environ.get("RELEASE_MERGER_IDS", ""))
    if proof is not None:
        args.directory.mkdir(exist_ok=True)
        write_json(args.directory / "proof.json", proof)
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
            print(f"revision={merged}", file=output)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError) as exc:
        raise SystemExit(f"Release publication stopped: {exc}") from None
