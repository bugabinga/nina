# Nina developer tasks

Use `mise tasks` in a trusted checkout to list the available tasks.
The task files live in `mise-tasks/` and use the Nushell version pinned in `mise.toml`, without loading your Nu configuration.
Local development and GitHub Actions use the same task names.

## Check a change

`mise run test` runs all three suites: `test:record`, `test:preview` and `test:replay`.
Run one by name to narrow a failure, for example `mise run test:record`.
Release tests exercise temporary Git repositories, not the live GitHub repository.

`mise run replay` checks a recorded text-grid redraw, including the continuation cell after a wide character in both splits.
To check a different recording, use `mise run replay -- 'fixtures/split grid.json'`.
A mismatch reports the failed expectation and a reproduction command.
A pass does not verify Nina's renderer or native integration.

## Inspect release notes without writing to GitHub

`mise run release:record preview event.json` checks an ordinary PR event and prints its public entry or internal classification.
If you omit the filename, the task reads `GITHUB_EVENT_PATH`.

`mise run release:preview --repo bugabinga/nina` prints a draft from local Git history and notes.
Missing notes appear as unclassified commits; the task does not fetch them from `origin`.
The default range starts after the initial handoff at version `0.0.0` and ends at `HEAD`.
Use `--head REV` for a different endpoint; set `--baseline SHA` and `--base-version VERSION` together for a different starting point.
The baseline must be a full first-parent commit SHA.

## Tasks that write to GitHub

| Invocation after `mise run` | Effect |
|---|---|
| `release:record preview-live` | Reads live PR metadata and posts classification status on the PR head. |
| `release:record capture` | Reads a merged event and pushes a Git note to `refs/notes/nina-release` on `origin`; refuses to overwrite a conflicting record. |
| `release:preview --repo OWNER/REPO --sync` | Creates or refreshes the bot-managed draft PR if the range contains classified changes; does not tag or publish. |
| `release:labels` | Creates or updates release labels in the GitHub CLI's selected repository; set `GH_REPO` explicitly outside CI. |
