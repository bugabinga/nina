<!-- nina-release-candidate:v1 1.0.0 -->
# Release v1.0.0

**Merge only after the current candidate checks pass.**

Proposed version: **1.0.0**
Baseline: `c9291a8f24cd2b447f85915b4dff7e97bc2debf3` (v0.2.1)
History through the baseline is excluded prehistory.
Main: `b13c155f21b0e8aadb9fb14476bffd7dbb56870b`

## Breaking

- Follow Neovim’s ui2 layout and keep edits visible across session changes ([#122](https://github.com/bugabinga/nina/pull/122))
  - Migration: Adjust Neovim’s ui2 message targets instead of relying on Nina’s old command box, message card or docked pager\. Try \`:set cmdheight=1\` to reserve a row for short messages\. If a window now fits fewer rows or columns, remove its font or line spacing override to inherit the editor’s metrics\.

## Feature

None.

## Fix

- Keep trackpad clicks on the line you saw before Neovim scrolled ([#127](https://github.com/bugabinga/nina/pull/127))

## Audit (not release notes)

None.

## Unclassified first-parent commits

None.
