#!/usr/bin/env python3
#MISE description="Publish the latest verified Nina release using local gh"
"""Build in read-only CI. Publish locally from the reviewed squash."""

import argparse
import hashlib
import json
import os
import re
import subprocess
import tempfile
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path
from urllib.parse import urlencode
from zipfile import is_zipfile


REPOSITORY = "bugabinga/nina"
MANAGED_BRANCH = "automation/nina-release-preview"
BOT_ID = 41898282
TARGET_CHECKS = ("Replay / offline CLI",)
TARGET_WORKFLOW = ".github/workflows/targets.yml"
REQUIRED_MAIN_CHECKS = ("nina/release-classification", "rust", "nushell", *TARGET_CHECKS,
                        "Native / Linux", "Native / macOS", "Native / Windows")
GITHUB_ACTIONS_APP_ID = 15368  # Ruleset integration ID, not the bot user's ID.
REPOSITORY_ADMIN_ROLE_ID = 5
PACKAGES = {
    "nina-linux-x86_64.zip": "x86_64-unknown-linux-gnu",
    "nina-macos-aarch64.zip": "aarch64-apple-darwin",
    "nina-windows-x86_64.zip": "x86_64-pc-windows-msvc",
}
PLATFORMS = {"nina-linux-x86_64.zip": "Linux", "nina-macos-aarch64.zip": "macOS", "nina-windows-x86_64.zip": "Windows"}
LINUX = "nina-linux-x86_64.zip"
# RC1 predates independent jobs. Its aggregate checks failed on macOS runner capacity.
RC1 = (51482123026, "548d46e2fd4097373c3f08b42b2abb8ab7ed7c73")
SESSION_STEPS = ("Exercise native startup, editing and clean quit",
                 "Attach through Nvim's default server address and confirm quits without exit hooks")
PACKAGE_STEP = "Build, extract and verify the native package"
RC_VERSION = re.compile(r"0\.0\.0-rc([1-9][0-9]*)")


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
    if result.returncode and args[0] == "mise":
        raise ValueError(f"{args[3]} failed: {result.stderr.decode(errors='replace').strip()}")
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

    def download(self, artifact_id, file):
        # Raw ZIP artifacts are release bytes, not containers to unpack or execute.
        with file.open("xb") as stream:
            result = subprocess.run(["gh", "api", "--hostname", "github.com",
                                     f"repos/{self.repo}/actions/artifacts/{artifact_id}/zip"], stdout=stream)
        require(result.returncode == 0, f"Could not download {file.name}")

    def write(self, method, path, payload):
        raw = command("gh", "api", "--hostname", "github.com", f"repos/{self.repo}/{path}",
                      "--method", method, "--header", "Content-Type: application/json", "--input", "-",
                      input=json.dumps(payload).encode("utf-8"))
        return json.loads(raw)

    def upload(self, release_id, file):
        # Never pass a response-provided URL or use an upload mode that replaces assets.
        url = (f"https://uploads.github.com/repos/{self.repo}/releases/{release_id}/assets?"
               + urlencode({"name": file.name}))
        command("gh", "api", "--hostname", "github.com", url, "--method", "POST",
                "--header", "Content-Type: application/octet-stream", "--input", str(file))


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
    # A failed-jobs rerun does not repeat the successful matrix legs.
    jobs = gh.list(f"actions/runs/{run_id}/jobs?filter=all", "jobs")
    attempts = {}
    for name in TARGET_CHECKS:
        matches = [it for it in jobs if it["name"] == name]
        require(matches, f"Missing target check: {name}")
        latest = max(identifier(it["run_attempt"]) for it in matches)
        matches = [it for it in matches if it["run_attempt"] == latest]
        require(latest <= attempt and len(matches) == 1, f"Ambiguous target check: {name}")
        attempts[name] = latest
        job = matches[0]
        require(job["run_id"] == run_id and job["head_sha"] == head and job["status"] == "completed"
                and job["conclusion"] == "success" and time(job["completed_at"]) <= merged_at,
                f"Target check did not succeed on the reviewed head before merge: {name}")
    return {"run_id": run_id, "attempt": attempt, "jobs": attempts}


def verify_history(gh, pr, merged):
    head = sha(pr["head"]["sha"])
    notes = "refs/notes/nina-release"
    command("git", "fetch", "--tags", "origin", "refs/heads/main:refs/remotes/origin/main", f"{notes}:{notes}")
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


def package_jobs(gh, revision, run_id):
    # The latest job listing includes successful legs retained across failed-job reruns.
    jobs = gh.list(f"actions/runs/{run_id}/jobs", "jobs")
    indexed = {job["name"]: job for job in jobs}
    require(len(indexed) == len(jobs), "Ambiguous release jobs")
    for job in jobs:
        require(job["run_id"] == run_id and job["head_sha"] == revision and job["status"] == "completed",
                "Stale or incomplete release job")

    def passed(name, *steps):
        job = indexed.get(name)
        require(job is not None, f"Missing release job: {name}")
        completed = {step["name"] for step in job.get("steps", []) if step["conclusion"] == "success"}
        return job["conclusion"] == "success" and completed.issuperset(steps)

    require(passed("authorize"), "Release build was not authorized")
    require(passed("build / Resolve target revision") and passed("build / Replay / offline CLI"),
            "Missing release revision or replay acceptance")
    if (run_id, revision) == RC1:
        mac = indexed.get("build / Session + Package / macOS", {})
        require(mac.get("conclusion") == "cancelled" and mac.get("steps") == []
                and passed("build / Package / Linux", PACKAGE_STEP)
                and passed("build / Package / Windows", PACKAGE_STEP)
                and passed("build / Session / Windows", *SESSION_STEPS), "Unexpected RC1 build evidence")
        return {LINUX, "nina-windows-x86_64.zip"}

    verified = set()
    for name, platform in PLATFORMS.items():
        session = () if name == LINUX else SESSION_STEPS
        if passed(f"build / Native / {platform}", *session, PACKAGE_STEP, "Upload verified ZIP"):
            verified.add(name)
    require(LINUX in verified, "Linux package verification is required")
    return verified


def select_artifacts(gh, revision, repo_id, run_id):
    verified = package_jobs(gh, revision, run_id)
    artifacts = gh.list(f"actions/runs/{run_id}/artifacts", "artifacts")
    require(sorted(a["name"] for a in artifacts) == sorted(verified),
            "Expected one artifact per verified release target")
    packages = {}
    for artifact in artifacts:
        name = artifact["name"]
        run = artifact["workflow_run"]
        digest = artifact["digest"]
        require(run["id"] == run_id and run["head_sha"] == revision and run["head_branch"] == "main"
                and run["repository_id"] == repo_id and run["head_repository_id"] == repo_id,
                f"Artifact is not bound to the release push: {name}")
        require(artifact["expired"] is False and re.fullmatch(r"sha256:[0-9a-f]{64}", digest),
                f"Artifact is expired or has no SHA-256 digest: {name}")
        packages[name] = {"artifact_id": identifier(artifact["id"]), "digest": digest,
                          "size": identifier(artifact["size_in_bytes"]), "target": PACKAGES[name]}
    require(len({p["artifact_id"] for p in packages.values()}) == len(packages), "Duplicate artifact IDs")
    return packages


def file_identity(file):
    require(file.is_file() and not file.is_symlink(), f"Missing or nonregular asset: {file.name}")
    with file.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"digest": f"sha256:{digest}", "size": file.stat().st_size}


def prepare_assets(directory, packages, proof, repo, run_id):
    assets = directory / "assets"
    require(LINUX in packages and packages.keys() <= PACKAGES.keys()
            and {path.name for path in assets.iterdir()} == packages.keys(), "Unexpected downloaded files")
    checksums = []
    for name in sorted(packages):
        identity = file_identity(assets / name)
        require(all(packages[name][key] == value for key, value in identity.items())
                and is_zipfile(assets / name), f"Downloaded package failed digest, size or ZIP validation: {name}")
        checksums.append(f"{identity['digest'].removeprefix('sha256:')}  {name}\n")
    (assets / "SHA256SUMS").write_text("".join(checksums), encoding="utf-8")
    write_json(assets / "provenance.json", {
        "schema": "nina-release-v1", "repository": repo, "version": proof["version"],
        "source_commit": proof["commit"], "candidate_head": proof["candidate_head"],
        "pull_request": proof["pull_request"], "candidate_checks": proof["candidate_checks"],
        "build": {"run_id": run_id, "workflow": TARGET_WORKFLOW,
                  "run_url": f"https://github.com/{repo}/actions/runs/{run_id}", "revision": proof["commit"]},
        "packages": packages,
    })
    write_json(directory / "verified-assets.json", {name: file_identity(assets / name) for name in (*packages, "SHA256SUMS", "provenance.json")})


def verify_tag(gh, tag, revision):
    ref = f"refs/tags/{tag}"
    tags = [item for item in gh.api(f"git/matching-refs/tags/{tag}") if item["ref"] == ref]
    if not tags:
        return False
    require(len(tags) == 1 and tags[0]["object"]["sha"] == revision and tags[0]["object"]["type"] == "commit",
            f"{tag} already exists but does not directly tag the release commit")
    return True


def verify_uploaded(gh, release_id, expected):
    uploaded = set()
    for asset in gh.list(f"releases/{release_id}/assets"):
        name = asset["name"]
        require(name in expected and name not in uploaded, "Unexpected or duplicate release asset")
        require(asset["state"] != "starter", f"Incomplete GitHub starter asset requires maintainer inspection: {name}")
        require(asset["state"] == "uploaded" and all(asset[key] == value for key, value in expected[name].items()),
                f"Existing asset does not match verified bytes; refusing to replace {name}")
        uploaded.add(name)
    return uploaded


def publish(gh, directory, proof, run_id, publisher_id):
    version = proof["version"]
    require(RC_VERSION.fullmatch(version), "Only 0.0.0-rcN prereleases may be published")
    tag = f"v{version}"
    revision = sha(proof["commit"])
    expected = read_json(directory / "verified-assets.json")
    assets = directory / "assets"
    names = [name for name in PACKAGES if name in expected]
    require(LINUX in names and expected == {name: file_identity(assets / name)
            for name in (*names, "SHA256SUMS", "provenance.json")}, "Verified local assets changed")
    missing = [platform for name, platform in PLATFORMS.items() if name not in names]
    notice = f"\n\nUnavailable for this prerelease: {', '.join(missing)}." if missing else ""
    marker = f"<!-- nina-release:v1 commit={revision} pr={identifier(proof['pull_request'])} run={run_id} -->"
    metadata = {"tag_name": tag, "name": f"Release {tag}",
                "body": f"{marker}\n\n{proof['public_notes']}{notice}", "prerelease": True}
    releases = [item for item in gh.list("releases") if item["tag_name"] == tag]
    require(len(releases) <= 1, f"Multiple releases already use {tag}")
    tagged = verify_tag(gh, tag, revision)
    if releases:
        require(tagged, "Existing release has no verified tag")
        current = releases[0]
    else:
        if not tagged:
            gh.write("POST", "git/refs", {"ref": f"refs/tags/{tag}", "sha": revision})
            require(verify_tag(gh, tag, revision), "Tag creation could not be confirmed")
        # GitHub ignores target_commitish when a tag already exists; the ref check is authoritative.
        current = gh.write("POST", "releases", {**metadata, "target_commitish": revision, "draft": True})
    def check_metadata(item):
        require(item["author"]["id"] == publisher_id and item["author"]["type"] == "User"
                and all(item[key] == value for key, value in metadata.items()),
                "Release metadata differs from this run's managed release; refusing to change it")

    check_metadata(current)
    release_id = identifier(current["id"])
    uploaded = verify_uploaded(gh, release_id, expected)
    if current["draft"] is False:
        require(uploaded == set(expected), "Published release is incomplete; refusing to change it")
        print(f"{tag} is already published and matches this run")
        return
    require(current["draft"] is True, "Release draft state is ambiguous")
    for name in expected:
        if name not in uploaded:
            gh.upload(release_id, assets / name)
    require(verify_uploaded(gh, release_id, expected) == set(expected), "Draft assets are incomplete")
    require(verify_tag(gh, tag, revision), "Release tag disappeared before publication")
    latest = gh.api(f"releases/{release_id}")
    check_metadata(latest)
    require(latest["id"] == release_id and latest["draft"] is True, "Release draft changed before publication")
    result = gh.write("PATCH", f"releases/{release_id}", {"draft": False, "prerelease": True, "make_latest": "false"})
    check_metadata(result)
    require(result["id"] == release_id and result["draft"] is False, "Publication could not be confirmed")
    print(f"Published {tag} at {revision}")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def write_json(path, obj):
    path.write_text(json.dumps(obj, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def output(name, value):
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as file:
        print(f"{name}={value}", file=file)


def authorize_build():
    require(os.environ.get("NINA_RELEASE_ENABLED") == "true", "Release publication is disabled")
    require(os.environ.get("GITHUB_EVENT_NAME") == "push" and os.environ.get("GITHUB_REF") == "refs/heads/main"
            and os.environ.get("GITHUB_REF_PROTECTED") == "true", "Release publication requires a protected main push")
    gh = GitHub(os.environ["GITHUB_REPOSITORY"])
    merged = sha(os.environ["GITHUB_SHA"])
    repo_id = identifier(int(os.environ["GITHUB_REPOSITORY_ID"]))
    if authorize(gh, merged, repo_id, os.environ.get("RELEASE_MERGER_IDS", "")) is not None:
        output("revision", merged)


def verified_build(gh, merged, repo_id):
    runs = gh.list(f"actions/workflows/release-publish.yml/runs?event=push&branch=main&head_sha={merged}",
                   "workflow_runs")
    require(len(runs) == 1, f"Expected exactly one Release build for {merged}, found {len(runs)}")
    run = runs[0]
    run_id = identifier(run["id"])
    require(run["path"] == ".github/workflows/release-publish.yml"
            and run["event"] == "push" and run["head_branch"] == "main" and run["head_sha"] == merged
            and run["repository"]["id"] == run["head_repository"]["id"] == repo_id
            and run["status"] == "completed"
            and (run["conclusion"] == "success" or ((run_id, merged) == RC1 and run["conclusion"] == "failure")),
            "Expected a successful Release build for this exact main commit")
    return run_id


def latest_release(ref):
    commit = command("git", "log", ref, "--first-parent", "-1", "--format=%H", "--", ".github/nina-release.md")
    require(commit.strip(), f"No managed release on {ref}")
    return sha(commit.strip())


def checked_main(gh):
    require(command("git", "branch", "--show-current").strip() == "main",
            "Publish from the main branch")
    require(not command("git", "status", "--porcelain", "--untracked-files=all"), "Publish from a clean checkout")
    head = sha(command("git", "rev-parse", "HEAD").strip())
    main = gh.api("branches/main")
    require(main["protected"] is True, "main is not protected")
    require(head == main["commit"]["sha"], "Local main does not match GitHub main")
    return head


def rulesets(gh):
    return [gh.api(f"rulesets/{identifier(rule['id'])}") for rule in gh.list("rulesets")]


def covers(ruleset, target, selectors):
    # Accept only the documented selectors, with no exclusions. A match for one
    # example tag cannot establish coverage of the entire release tag pattern.
    if ruleset.get("enforcement") != "active" or ruleset.get("target") != target:
        return False
    names = ruleset.get("conditions", {}).get("ref_name", {})
    include = names.get("include")
    return (names.get("exclude") == [] and isinstance(include, list)
            and any(selector in include for selector in selectors))


def rules(ruleset, kind):
    return [rule for rule in ruleset["rules"] if rule["type"] == kind]


def verifies_main_checks(parameters):
    if parameters.get("strict_required_status_checks_policy") is not True:
        return False
    checks = parameters.get("required_status_checks")
    if not isinstance(checks, list):
        return False
    actions_contexts = {check["context"] for check in checks
                        if type(check.get("integration_id")) is int
                        and check["integration_id"] == GITHUB_ACTIONS_APP_ID}
    return actions_contexts.issuperset(REQUIRED_MAIN_CHECKS)


def admin_creation_bypass(actors):
    if not isinstance(actors, list) or len(actors) != 1:
        return False
    actor = actors[0]
    return (actor.get("actor_type") == "RepositoryRole" and type(actor.get("actor_id")) is int
            and actor["actor_id"] == REPOSITORY_ADMIN_ROLE_ID and actor.get("bypass_mode") == "always")


def verify_repository_settings(gh, login, *, default_branch=None):
    """Require the documented rulesets and admin permission before release writes."""
    rulesets_ = rulesets(gh)
    main_selectors = ["refs/heads/main"]
    if default_branch == "main":
        main_selectors.append("~DEFAULT_BRANCH")
    # An omitted bypass list is not evidence that no actor can bypass the ruleset.
    main = [rs for rs in rulesets_ if covers(rs, "branch", main_selectors) and rs.get("bypass_actors") == []]
    require(main, "Add an active ruleset covering main with no bypass actors")
    # The required contexts themselves must be strict. An unrelated strict check is not enough.
    require(any(verifies_main_checks(rule.get("parameters") or {}) for rs in main
                for rule in rules(rs, "required_status_checks")),
            "Require main to be up to date and require these checks from GitHub Actions in the same rule: "
            + ", ".join(REQUIRED_MAIN_CHECKS))
    pulls = [rule.get("parameters") or {} for rs in main for rule in rules(rs, "pull_request")]
    require(any(p.get("allowed_merge_methods") == ["squash"] for p in pulls),
            "Require squash-only pull requests on main without bypass")
    require(any(p.get("required_review_thread_resolution") is True for p in pulls),
            "Require resolved review threads on main without bypass")
    tags = [rs for rs in rulesets_ if covers(rs, "tag", ("refs/tags/v*",))]
    require(any(rs.get("bypass_actors") == [] and rules(rs, "deletion")
                and any(rule.get("parameters") is None for rule in rules(rs, "update")) for rs in tags),
            "Add an active ruleset for refs/tags/v* that forbids updating and deleting tags without bypass")
    require(any(rules(rs, "creation") and admin_creation_bypass(rs.get("bypass_actors")) for rs in tags),
            "Add a separate active creation restriction for refs/tags/v* with only the repository admin role "
            "allowed to bypass it (Always)")
    require(gh.api(f"collaborators/{login}/permission")["permission"] == "admin",
            "Publish as a repository administrator")


@contextmanager
def detached_checkout(path, revision):
    command("git", "worktree", "add", "--detach", str(path), sha(revision))
    try:
        yield path
    finally:
        # Only the disposable checkout we created, never a maintainer's gh-pages worktree.
        command("git", "worktree", "remove", "--force", str(path))


def latest_rc(gh):
    # GitHub's Latest endpoint deliberately excludes prereleases.
    numbers = [int(match[1]) for item in gh.list("releases")
               if item["prerelease"] and not item["draft"] and item["tag_name"].startswith("v")
               and (match := RC_VERSION.fullmatch(item["tag_name"][1:]))]
    require(numbers, "No published Nina prerelease")
    return f"v0.0.0-rc{max(numbers)}"


def publish_manual(gh, directory, proof):
    tag = f"v{proof['version']}"
    require(latest_rc(gh) == tag, "Refusing to replace help for a newer release")
    pages = gh.api("pages")
    require(pages["build_type"] == "legacy" and pages["source"]["branch"] == "gh-pages"
            and pages["source"]["path"] == "/", "Expected Pages to serve gh-pages at /")
    base = sha(gh.api("git/ref/heads/gh-pages")["object"]["sha"])
    remote = f"https://github.com/{gh.repo}.git"
    auth = ["-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential"]
    command("git", *auth, "fetch", "--no-tags", remote, "refs/heads/gh-pages")
    with detached_checkout(directory / "release", proof["commit"]) as source, \
            detached_checkout(directory / "site", base) as site:
        command("mise", "run", "--skip-tools", "manual-pages", str(source), str(site))
        command("git", "add", "-A", "--", "help/", cwd=site)
        if not command("git", "diff", "--cached", "--name-only", cwd=site):
            print(f"Hosted manual source already matches {tag}")
            return
        command("git", "commit", "-m", f"Publish Nina manual for {tag}", cwd=site)
        require(latest_rc(gh) == tag, "Latest release changed during staging")
        command("git", *auth, "push", remote, "HEAD:refs/heads/gh-pages", cwd=site)
        print(f"Pushed {tag} help to gh-pages; GitHub Pages builds it asynchronously")


def publish_local(expected_run):
    require(not os.environ.get("GITHUB_ACTIONS"), "Publish locally, not from GitHub Actions")
    origin = command("git", "remote", "get-url", "origin").strip().removesuffix(".git")
    require(origin in (f"git@github.com:{REPOSITORY}", f"https://github.com/{REPOSITORY}"),
            "Expected Nina's GitHub origin")
    gh = GitHub(REPOSITORY)
    head = checked_main(gh)
    merged = latest_release(head)
    variables = {v["name"]: v["value"] for v in gh.list("actions/variables", "variables")}
    require(variables.get("NINA_RELEASE_ENABLED") == "true", "Release publication is disabled")
    allowed = variables.get("RELEASE_MERGER_IDS", "")
    user = json.loads(command("gh", "api", "--hostname", "github.com", "user"))
    publisher_id = identifier(user["id"])
    require(user["type"] == "User" and str(publisher_id) in allowed.split(","), "Unapproved publisher")
    require(gh.api("immutable-releases")["enabled"] is True, "Enable immutable releases")
    repository = json.loads(command("gh", "api", "--hostname", "github.com", f"repos/{REPOSITORY}"))
    verify_repository_settings(gh, user["login"], default_branch=repository.get("default_branch"))
    repo_id = identifier(repository["id"])
    run_id = verified_build(gh, merged, repo_id)
    require(expected_run is None or expected_run == run_id, "Run ID does not match the release build")
    # Use the repository settings for the nested candidate verifier, not shell overrides.
    os.environ.update(NINA_RELEASE_ENABLED="true", VAR_BASELINE=variables.get("RELEASE_BASELINE_SHA", ""),
                      VAR_VERSION=variables.get("RELEASE_BASE_VERSION", ""))
    proof = authorize(gh, merged, repo_id, allowed)
    require(proof is not None, "Not a managed release squash")
    packages = select_artifacts(gh, merged, repo_id, run_id)
    with tempfile.TemporaryDirectory(prefix="nina-publish-") as temp:
        directory = Path(temp)
        assets = directory / "assets"
        assets.mkdir()
        for name, package in packages.items():
            gh.download(package["artifact_id"], assets / name)
        prepare_assets(directory, packages, proof, gh.repo, run_id)
        require(checked_main(gh) == head, "main changed during verification")
        publish(gh, directory, proof, run_id, publisher_id)
        try:
            publish_manual(gh, directory, proof)
        except (ValueError, KeyError, TypeError, OSError) as exc:
            raise SystemExit(f"Release is public, but manual refresh failed: {exc}. Retry release:publish.") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--authorize-build", action="store_true", help=argparse.SUPPRESS)
    mode.add_argument("run_id", nargs="?", type=int, help="optionally require this exact build ID")
    args = parser.parse_args()
    if args.authorize_build:
        authorize_build()
    else:
        publish_local(args.run_id)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, TypeError, OSError) as exc:
        raise SystemExit(f"Release publication stopped: {exc}") from None
