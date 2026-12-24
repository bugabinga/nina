# Rules

- Keep only enduring operating constraints here, without links to research or specs.
- Verify Nvim behavior against the targeted version’s documentation and source; distinguish verified facts, heuristics and experimental APIs.
- Treat Nvim as the authority on editor state and input semantics; never infer semantic controls by parsing rendered cells.
- Prefer protocol metadata and identify extra API calls explicitly.
- Identify window roles from Nvim metadata, never from stacking order, geometry or rendered cells.
- Compose specialized presentation with effective Nvim options; preserve user choices and fall back to ordinary grid rendering when identity is unknown.
- Keep diagnostic controls separate from the rendered workspace.
- Use the same state and presentation logic for live events and replay; pass external observations explicitly.
- Preserve observable event order, input targets and effects when batching or coalescing.
- Prioritize input latency and correct editor state over decorative work; never drop required protocol updates to improve frame rate.
- Keep platform dependencies outside the replayable core; Nina owns their observable contract.
- Check correctness against independent expectations at the boundary under test; replay cannot prove native integration.
- Compare performance on comparable hardware and workloads; distinguish measured cost from conjecture.

## Rust API documentation

- Document public Rust APIs with rustdoc so callers can use them without reading the implementation.
- Explain contracts, failure modes and relevant invariants; use tested examples where they clarify correct use.

## Issues

GitHub is the source of truth.
`.system/issues/` lists mirrors, not open issues.
**Keep the directory when an issue closes.**
Update its state on the System board and reuse the same mirror if reopened.

### `/system issue`

1. Verify and reuse the supplied GitHub issue number or URL, otherwise search Nina’s repository.
2. If no match exists, this command authorizes creating an issue only in Nina’s repository.
3. Stop if lookup, creation or URL verification fails.
4. Create or reuse exactly one mirror per verified GitHub URL, containing only the title, `data-specs` and link.

Keep symptoms, impact, reproduction, evidence and discussion on GitHub.

### Reporting and syncing

Check GitHub before reporting or updating issue state.
Never close or reopen a GitHub issue just to match the board.

| GitHub | System board |
| --- | --- |
| Open or reopened | `open` |
| Closed as completed | `done` |
| Closed as not planned | `dropped` |
| Unavailable or closure reason unclear | Leave unchanged and report why |

## Commits, PRs and changelog

- Commit as you work, one logical change per commit.
- Write commit messages that explain what changed and why.
- Before merge, squash fixups when that makes the history easier to read; preserve independently useful commits.
- Keep each PR focused on one reviewable outcome.
- Give ordinary PRs reader-facing titles and write their descriptions to stand alone as squash commits: start with the problem and why it mattered, explain the decision and its trade-off, then show the outcome.
- Use GFM and choose evidence that fits: a table for alternatives, a diagram for a flow, before-and-after screenshots for appearance, or a short clip for motion and interaction.
- Say what was verified and what remains uncertain; write with personality and use dry humor where it fits.
- Run PR checks on Linux only. Build native packages after an authorized release squash or by manual request.
- Require verified Linux packages. Include Windows and macOS only after native verification and name unavailable platforms in release notes.
- Publish Nina only as GitHub prereleases (`v0.0.0-rc1`, `v0.0.0-rc2`, …) until Oliver explicitly changes this policy.
- Increment the RC number once per published release, never per PR, draft refresh or retry.
- Before merge, review the changelog preview and choose exactly one label: `release:breaking`, `release:feature`, `release:fix` or `release:internal`.
- For breaking changes, describe what users must do under `## Migration`.
- Generate public release notes from reviewed PR metadata at merge, not commit subjects or a manually edited changelog.
- Keep internal changes traceable but out of public notes.
