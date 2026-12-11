# Nina developer tasks

Use `mise tasks` in a trusted checkout to list the available tasks.
The task files live in `mise-tasks/` and use the Nushell version pinned in `mise.toml`, without loading your Nu configuration.
Local development and GitHub Actions use the same task names.

## Check a change

`mise run test` runs all `test:*` suites, including the brand asset build.
Run one by name to narrow a failure, for example `mise run test:record`.
Release tests exercise temporary Git repositories, not the live GitHub repository.

`mise run replay` checks a recorded text-grid redraw, including the continuation cell after a wide character in both splits.
To check a different recording, use `mise run replay -- 'fixtures/split grid.json'`.
A mismatch reports the failed expectation and a reproduction command.
A pass does not verify Nina's renderer or native integration.

## Build the brand assets

`mise run brand:build` builds both modes from `assets/brand/` using only the pinned Nushell.
Edit `burning-tip.svg` for the seal, `notch.svg` for the four drawn letters (not a font), and `imprint.svg.in` for their placement and overlap.
Both inputs are self-contained `<svg>` fragments with unitless intrinsic width and height, a viewBox and distinct IDs; the wordmark takes its ink from `fill="currentColor"`.
In `palette.toml`, `[master]` binds the drawing’s original six-digit `fill` and `stop-color` hex values to names; register new artwork paints here rather than recoloring paths in the build task.
Edit `[base]` to change a paint for both modes without touching the master.
`[light]` and `[dark]` override the shared palette and supply surface and lettering colors.
The surface is a suggested backdrop, not a rectangle baked into the artwork.

Each build writes `generated/{light,dark}/` under the brand folder: the resolved `palette.json`, themed seal and lettering, and a standalone `imprint.svg` combining the large master with Notch.
For a standalone seal around 192 px use `burning-tip-medium.svg`; around 48 px use `burning-tip-small.svg`.
These are separate optical drawings, not automatic reductions: palette edits propagate to all three, while silhouette changes need an intentional edit to each drawing.
Future assets can consume that same palette and artwork without copying the master or its colors.
Generated files are local outputs; commit the inputs and rebuild rather than editing the outputs.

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
