<!-- nina-release-candidate:v1 0.2.0 -->
# Release v0.2.0

**Merge only after the current candidate checks pass.**

Proposed version: **0.2.0**
Baseline: `3ade5be82229ca33afa84445eda13928a3e4e654` (v0.1.0)
History through the baseline is excluded prehistory.
Main: `11b754ea9c3c2f74f23af3fb4db317d648249006`

## Breaking

None.

## Feature

- Bundle Nugu Code and fit icons to their Neovim cells ([#88](https://github.com/bugabinga/nina/pull/88))
- Respect Neovim cursor styles, pointer reporting and completion limits ([#92](https://github.com/bugabinga/nina/pull/92))
- Compare completion motion at the same recorded tick ([#90](https://github.com/bugabinga/nina/pull/90))
- Identify Nina during Neovim startup with vim\.g\.nina ([#86](https://github.com/bugabinga/nina/pull/86))
- Follow desktop light and dark preferences in owned sessions ([#91](https://github.com/bugabinga/nina/pull/91))

## Fix

- Keep recovery visible when the editor connection disappears ([#82](https://github.com/bugabinga/nina/pull/82))
- Use the captured viewport for accessibility checks and announce delayed buffer state ([#84](https://github.com/bugabinga/nina/pull/84))
- Keep completion choices readable and select the row you click ([#81](https://github.com/bugabinga/nina/pull/81))
- Keep half\-page and mouse wheel scrolling smooth ([#66](https://github.com/bugabinga/nina/pull/66))
- Keep plugin borders and sign feedback faithful to Neovim ([#87](https://github.com/bugabinga/nina/pull/87))
- Keep command entry anchored and long manual previews readable ([#85](https://github.com/bugabinga/nina/pull/85))
- Inspect the painted cell and keep the same selection when scrubbing ([#89](https://github.com/bugabinga/nina/pull/89))
- Report editor focus changes to Neovim across native windows ([#93](https://github.com/bugabinga/nina/pull/93))
- Reduce the cost of tab previews while editing highlighted splits ([#95](https://github.com/bugabinga/nina/pull/95))

## Audit (not release notes)

- [#48](https://github.com/bugabinga/nina/pull/48)
- [#49](https://github.com/bugabinga/nina/pull/49)
- [#83](https://github.com/bugabinga/nina/pull/83)
- [#94](https://github.com/bugabinga/nina/pull/94)

## Unclassified first-parent commits

None.
