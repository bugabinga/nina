# Contributing to Nina

<img src="assets/brand/docs/seal.svg" width="48" height="48" alt="">

Use GitHub issue forms for bugs, regressions and feature requests.
Send security reports [privately](SECURITY.md).

Give each PR a title suitable for release notes and describe how you checked it.
Before merge, choose exactly one `release:` label: `breaking`, `feature`, `fix` or `internal`.
For breaking changes, describe the upgrade under `## Migration` in the PR body.
Review the rendered entry in the **Classify release change** job summary before merging.
Routine weekly Actions updates start as internal; reclassify any user-visible change.
Urgent security updates need not wait for the weekly version-update batch.

## Maintainer setup on GitHub

1. Land the workflows and scripts on trusted `main`; run **Install release labels** once.
2. In Actions settings, allow GitHub Actions to create pull requests; no repository-wide write-token default is needed.
3. After the first ordinary PR emits `nina/release-classification`, require that status from GitHub Actions on `main` and require PR review.
4. Keep squash merging as the only merge method so each reviewed PR becomes one commit on `main`.
   Use the PR title as the commit subject and the PR description as its body to preserve the reason for the change without listing intermediate commits.
5. Verify an ordinary PR on GitHub: conflicting labels fail the status on its current head; one valid label renders its entry; merging it creates a note and updates a single draft release PR.

The first release range starts **after** the original design handoff `ab535d8b7a988e4438c7aecb4d87da3c5a0c6251`, starting version `0.0.0`.
Every subsequent first-parent commit lacking a merged-event snapshot appears as a gap, including the bootstrap that installs the workflow.
Review gaps explicitly; do not move the baseline forward to hide them.
After a verified release, set `RELEASE_BASELINE_SHA` and `RELEASE_BASE_VERSION` together to its commit and version.
If capture fails, rerun the original merge-event workflow rather than reconstructing metadata from today's labels.
Metadata checks and merges are not atomic on GitHub; do not edit classification while merging.
If branch creation succeeds but draft PR creation fails, inspect the reserved branch before retrying; automation will not overwrite an orphan.

The draft is a preview, not a release action; do not merge it.
No workflow tags or publishes binaries.
The replay check exercises the recorded Nvim text-grid fixture, not Nina or a native platform.
Cargo updates and native release checks start when the workspace and artifact producers exist.
