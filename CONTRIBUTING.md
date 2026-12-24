# Contributing to Nina

<img src="assets/brand/docs/seal.svg" width="48" height="48" alt="">

Use GitHub issue forms for bugs, regressions and feature requests.
Send security reports [privately](SECURITY.md).

Give each PR a title suitable for release notes and describe how you checked it.
Nina ships prereleases only: `0.0.0-rc1`, `0.0.0-rc2`, and so on.
Labels group the release notes without changing the version.
Before merge, choose exactly one `release:` label: `breaking`, `feature`, `fix` or `internal`.
For breaking changes, describe the upgrade under `## Migration` in the PR body.
Review the rendered entry in the **Classify release change** job summary before merging.
Open PRs to `main` must not share a head commit because GitHub stores the required classification status per commit.
If classification reports a shared head, push a distinct commit or close the duplicate, then rerun classification.
Review each weekly batch as one change: Cargo workspace dependencies together, GitHub Actions together.
Both start as internal; reclassify any user-visible change.
If a batch fails, narrow it on a temporary branch and isolate breaking migrations.
Keep the next weekly batch together unless the failure demonstrates a lasting incompatibility.
Urgent security updates need not wait for the weekly version-update batch.

## Maintainer setup on GitHub

1. Land the workflows and scripts on trusted `main`; run **Install release labels** once.
2. In Actions settings, allow GitHub Actions to create pull requests; no repository-wide write-token default is needed.
3. After the first ordinary PR emits `nina/release-classification`, require that status from GitHub Actions on `main` and require PR review.
4. Keep squash merging as the only merge method so each reviewed PR becomes one commit on `main`.
   Use the PR title as the commit subject and the PR description as its body to preserve the reason for the change without listing intermediate commits.
5. Verify an ordinary PR on GitHub: conflicting labels fail the status on its current head; one valid label renders its entry; merging it creates a note and updates a single draft release PR.

The first release range starts **after** the original design handoff `ab535d8b7a988e4438c7aecb4d87da3c5a0c6251`, starting version `0.0.0`.
Two setup merges predate working capture: [#1](https://github.com/bugabinga/nina/pull/1) installed the workflows and [#3](https://github.com/bugabinga/nina/pull/3) documented squash merges.
The audit lists their exact commits as internal setup, not reconstructed merge events.
Every other first-parent commit without a snapshot appears as a gap.
Review gaps explicitly; do not move the baseline forward to hide them.
After the first managed release, the next range starts at the last published release commit.
If capture fails, rerun the original merge-event workflow rather than reconstructing metadata from today's labels.
Classification checks and merges are not atomic on GitHub; do not edit classification or open another PR with the same head while merging.
A retry can recover a pushed draft only if its recorded inputs reproduce the same tree.

Never merge a preview-only draft.
See [release setup and recovery](docs/releasing.adoc) before enabling managed candidates.
The offline replay check runs the Nina CLI on a recorded split with a wide glyph.
PR checks run on Linux only.
Run **Targets** manually to check platform-specific changes.
Release builds require Linux and include Windows and macOS only when their native checks pass.
