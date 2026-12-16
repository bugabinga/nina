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

- In Nina, `/system issue` means GitHub first: verify and reuse a supplied issue URL or number; otherwise search Nina’s GitHub repo for a match.
- If no match exists, the invocation authorizes creating the issue in Nina’s GitHub repo only.
- Keep symptom, impact, reproduction or evidence, and discussion on GitHub.
- Only after verifying the canonical GitHub URL, create or reuse exactly one System issue for it; retain only the required title, `data-specs` and link.
- If lookup or creation fails, stop rather than creating a local-only issue.
- Before reporting or reconciling mirror state, check GitHub: open or reopened → `open`; closed as completed → `done`; closed as not planned → `dropped`.
- If GitHub is unavailable or the closure reason is ambiguous, leave mirror state unchanged and report why.
- Never close or reopen a GitHub issue merely to match the System board.

## Commits, PRs and changelog

- Commit as you work, one logical change per commit.
- Write commit messages that explain what changed and why.
- Before merge, squash fixups when that makes the history easier to read; preserve independently useful commits.
- Keep each PR focused on one reviewable outcome.
- Give ordinary PRs reader-facing titles and write their descriptions to stand alone as squash commits: start with the problem and why it mattered, explain the decision and its trade-off, then show the outcome.
- Use GFM and choose evidence that fits: a table for alternatives, a diagram for a flow, before-and-after screenshots for appearance, or a short clip for motion and interaction.
- Say what was verified and what remains uncertain; write with personality and use dry humor where it fits.
- Before merge, review the changelog preview and choose exactly one label: `release:breaking`, `release:feature`, `release:fix` or `release:internal`.
- For breaking changes, describe what users must do under `## Migration`.
- Generate public release notes from reviewed PR metadata at merge, not commit subjects or a manually edited changelog.
- Keep internal changes traceable but out of public notes.
