<!-- nina-release-candidate:v1 0.0.0-rc2 -->
# Release v0.0.0-rc2

**Merge only after the current candidate checks pass.**

Proposed version: **0.0.0-rc2**
Baseline: `548d46e2fd4097373c3f08b42b2abb8ab7ed7c73` (v0.0.0-rc1)
History through the baseline is excluded prehistory.
Main: `8b350263e804cc4506ee3dbbf60b261688582685`

## Breaking

- Ship only the six Nugu faces Nina uses by default ([#159](https://github.com/bugabinga/nina/pull/159))
  - Migration: Install any extra Nugu families, weights or language fallbacks you use on the machine running Nina\. If you already installed Nugu Code, update it to 0\.4\.0 or remove the older copy to use the bundled faces\. An older installed family still wins and can turn the search icon into four boxes\. Nina no longer supplies Symbols Nerd Font Mono or its extra brand marks\. To keep the editor face in the sidebar or completion menu, set the family explicitly for that role\. \!\[Synthetic Neovim workspace with Nugu Code text, a terminal, a floating window and condensed sidebar labels\]\(https://github\.com/user\-attachments/assets/f88d092b\-de84\-4b8c\-a698\-a607649baa17\)

## Feature

- Keep Linux prereleases available when Windows or macOS runners are unavailable ([#161](https://github.com/bugabinga/nina/pull/161))
- Add Nina to the Linux app launcher and Open With menu ([#153](https://github.com/bugabinga/nina/pull/153))
- Jump directly to a setting or shortcut in the Nina manual ([#157](https://github.com/bugabinga/nina/pull/157))

## Fix

- Document how to preserve terminal output across split resizes ([#143](https://github.com/bugabinga/nina/pull/143))

## Audit (not release notes)

- [#156](https://github.com/bugabinga/nina/pull/156)
- [#158](https://github.com/bugabinga/nina/pull/158)

## Unclassified first-parent commits

None.
