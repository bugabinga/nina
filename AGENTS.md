# Nina

Read [project rules](.system/RULES.md) before working.
Use the [presentation spec](.system/specs/NINA-SPEC-RUIBTQWT-neovim-workspace-presentation/index.html) and its bundled interactive mockup for visual behavior.
Use the [session and replay spec](.system/specs/NINA-SPEC-NCVDP_IC-session-lifecycle-and-deterministic-replay/index.html) for lifecycle, config and deterministic input.

For Nvim claims, inspect [protocol evidence](.system/research/NINA-RESEARCH-VNW_Q_5Z-neovim-ui-protocol-evidence-and-limits/index.html) and the pinned v0.13.0 docs and source under `reference/neovim/`.
The [reference fetch script](scripts/fetch-nvim-ref.sh) replaces that local reference tree.
Start with `runtime/doc/api-ui-events.txt`, `api.txt` and `news.txt`.

State uncertainty; do not treat research candidates as selected libraries.

Run all build, format, lint, test, benchmark, and launch tasks through `mise` (`mise tasks`).
For live or test diagnosis, use Nina's structured `tracing` logs (`--log`, `--log-format`, `--log-file`, or `mise run test:rust --log <FILTER>`) as described in [debugging and logs](docs/debugging.adoc).
Never log buffer text, keystrokes, or clipboard contents, and never emit logs inside per-cell loops.
Diagnose in this order: tests and `mise run check` → `--log` → `nina replay` → `mise run bench` → `profile:*` → `debug:gdb`; never start with a debugger or profiler.

## Release QA

Before publishing a Nina release, run [release QA](.agents/skills/nina-qa/SKILL.md) on the exact candidate unless the user explicitly waives it.
Report blockers and missing coverage before proceeding.
Ordinary fixes, automated tests, pushes and merges do not trigger a campaign.

## GUI verification

- Default to isolated headless Weston on Linux (`--fake-seat`, GL renderer).
- Never disturb the user's desktop without explicit permission.
- Verify semantics and interaction through native accessibility APIs.
- Verify visual appearance through screenshots of actual rendered frames.
- Treat both channels as independent evidence; neither substitutes for the other.
- Use `mise run verify:ui-driver` for the headless accessibility integration test.
