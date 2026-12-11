# Neovim GUI frontend — project rules

A GPU-rendered GUI for Neovim. **We are a renderer of the Nvim UI protocol, nothing else.**
Architecture and tech stack are **undecided** — never presume them; propose and ask.
How people use their Nvim is not ours to prescribe.

## Read before working
- `docs/design.md` — every UI decision made so far, per element (the spec).
- `docs/protocol-notes.md` — verified protocol facts with source references (Nvim v0.13.0).
- `docs/open-questions.md` — unverified assumptions, heuristics, risks, undecided items.
- `mockup/index.html` — interactive reference of the *presentation* (open in a browser).
  Its fake Nvim is scripted and approximate; never copy its Nvim behaviour as truth.
- Nvim reference: run `scripts/fetch-nvim-ref.sh` → `reference/neovim/` (tag v0.13.0,
  `runtime/doc/` + selected `src/` and `runtime/lua/vim/_core/ui2*`).
  Key docs: `api-ui-events.txt` (UI protocol; `ui.txt` no longer exists), `api.txt`, `news.txt`.

## Ground rules (non-negotiable)
1. **Protocol truth first.** Before stating or relying on any Nvim behaviour, check
   `reference/neovim` (docs, then source). Mark anything unverified as such.
2. **Modern only.** Target Nvim ≥ 0.13. No deprecated APIs: no `ext_wildmenu`,
   no `ui-grid-old` events, no `hl_id`/`id_lm` in `mode_info_set`.
3. **ui2 is the baseline** for messages/cmdline (`vim._core.ui2`). The GUI receives them as
   floating-window grids (cells), not `msg_*`/`cmdline_*` events.
4. **Never parse cell content** (no guessing buttons from `[Y]es`, no reading statusline text).
   Present by *window role* and protocol metadata only.
5. **Worst case first:** huge codebases, 60+ buffers, 14+ tabs, long/unicode/URI names,
   wide chars, tiny/huge windows.
6. **No layout jumps.** Elements keep fixed sizes; content fills them. Size changes animate.
7. **Emphasis = importance/urgency** (contrast ladder): current > name > unique part > rest.
   Colors come from the user's highlight groups (`hl_group_set`), with minimum-contrast floors.
8. **Motion policy:** interactive motion (scroll, rubber band, cursor) vs decorative motion
   (grow-in, trail, ripple, shimmer, glows, typing ghost). OS reduce-motion limits only
   decorative by default (config: auto/full/reduced/none).
9. **Extra API calls are allowed but flagged** (⚠). Prefer protocol-native data.
10. Keep any debugging/inspector UI strictly separate from the rendered target UI.

## Conventions
- Tag claims in docs/code comments: ✓ verified (with file ref) · ⚠ heuristic/assumption · ⚗ experimental API.
- Update `docs/protocol-notes.md` when you verify something new; move resolved items out of
  `docs/open-questions.md`.
- The user prefers terse, dense communication. State uncertainty; don't overclaim.
