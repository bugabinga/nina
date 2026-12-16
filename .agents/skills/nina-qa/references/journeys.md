# Assignments

Choose work the tester can finish and verify with disposable files.
Vary the tasks across campaigns instead of scripting the same tour.

| PiPi preset | Example goal | Independent evidence |
| --- | --- | --- |
| qa-developer | Improve a shell script after consulting several manuals, then make an unrelated edit. | Exact saved bytes, unchanged neighbors, readable repeat lookups. |
| qa-power-user | Reorganize code across splits, navigate output, interrupt a command, recover and resume. | Intended target, cancellation, preserved unsaved changes and successful next edit. |
| qa-explorer | Find one of several similarly named files, change it and find your way back after a wrong turn. | Selected and focused items, actual opened path, disk result. |
| qa-visual-critic | Review a dense workspace at the cursor, viewport edges and split junctions. | Full frames plus crops of glyphs, icons, separators, prompts and underlying choices. |
| qa-adjudicator | Explain why two users see different results for the same operation. | Independent reproduction and a control changing one relevant condition. |

For a full campaign cover all four discovery perspectives, including navigation, interrupted work and recovery.
Include a real language server when available, a refused operation and a deliberate restart with work to return to.
Try a cold and a late repetition in the same process, after unrelated output, changed focus or layout.
Do not start a fresh editor to make a confusing result disappear.
If another frontend is the control, match Nvim, fixture, options, size and font as closely as possible and name differences.
A test of one code action does not clear an unidentified action.
Use the normal release profile and a representative customized fixture where available, never the user's live project or unrestricted init.
Compare an older revision only in its own isolated environment.

## Suggested reading

These are starting points, not required reading or access limits.
Every role may consult any relevant documentation whenever useful.

- **Developer:** Nina’s bundled manual or [manual sources](../../../../docs/manual/) and Nvim `:help` for the task at hand.
- **Power user:** Installed Nvim `:help` for full command and option references, plus [Nina’s GUI option coverage](../../../../docs/neovim-gui-options.adoc).
- **Explorer:** Try visible cues first if useful, then compare what you expected with either manual.
- **Visual critic:** Compare actual frames with the [presentation spec](../../../../.system/specs/NINA-SPEC-RUIBTQWT-neovim-workspace-presentation/index.html) and [interactive mockup](../../../../.system/specs/NINA-SPEC-RUIBTQWT-neovim-workspace-presentation/assets/workspace.html).
- **Adjudicator:** After independent reproduction, check disputed behavior against the pinned Nvim docs and source under `reference/neovim/` and Nina’s implementation under `crates/`.

Check versions before attributing a discrepancy to Nina.
The pinned checkout contains selected files, not the entire Nvim manual.
