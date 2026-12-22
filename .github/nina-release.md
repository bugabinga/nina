<!-- nina-release-candidate:v1 1.0.0 -->
# Release v1.0.0

**Merge only after the current candidate checks pass.**

Proposed version: **1.0.0**
Baseline: `c9291a8f24cd2b447f85915b4dff7e97bc2debf3` (v0.2.1)
History through the baseline is excluded prehistory.
Main: `c9d1ffb441a4516ab7170fd8d28c6f9c94c13478`

## Breaking

- Follow Neovim’s ui2 layout and keep edits visible across session changes ([#122](https://github.com/bugabinga/nina/pull/122))
  - Migration: Adjust Neovim’s ui2 message targets instead of relying on Nina’s old command box, message card or docked pager\. Try \`:set cmdheight=1\` to reserve a row for short messages\. If a window now fits fewer rows or columns, remove its font or line spacing override to inherit the editor’s metrics\.

## Feature

None.

## Fix

- Keep trackpad clicks on the line you saw before Neovim scrolled ([#127](https://github.com/bugabinga/nina/pull/127))
- Follow announced Neovim restarts after a Linux socket reset ([#128](https://github.com/bugabinga/nina/pull/128))
- Keep edits visible after reconnecting to a Neovim server with multiple tabs ([#135](https://github.com/bugabinga/nina/pull/135))

## Audit (not release notes)

- [#134](https://github.com/bugabinga/nina/pull/134)
- [#125](https://github.com/bugabinga/nina/pull/125)
- [#126](https://github.com/bugabinga/nina/pull/126)
- [#136](https://github.com/bugabinga/nina/pull/136)
- Release QA rejected #124; never publish this squash: `4b2bdc8b0ff7251666295e88f1377f965a71450e`

## Unclassified first-parent commits

None.
