<!-- nina-release-candidate:v1 0.1.0 -->
# Release v0.1.0

**Merge only after the current candidate checks pass.**

Proposed version: **0.1.0**
Baseline: `ab535d8b7a988e4438c7aecb4d87da3c5a0c6251` (v0.0.0)
History through the baseline is excluded prehistory (initial handoff).
Main: `1473109cbd40bc521d826d28f713cdb2c60efc85`

## Breaking

None.

## Feature

- Give Nina a recognizable mark from README to favicon ([#9](https://github.com/bugabinga/nina/pull/9))
- Connect Nina to Neovim 0\.13 and replay sessions offline ([#10](https://github.com/bugabinga/nina/pull/10))
- Present the Nvim workspace in a real window with a keyboard\-reachable sidebar ([#13](https://github.com/bugabinga/nina/pull/13))
- Let 'guifont' size the sidebar and status chrome ([#18](https://github.com/bugabinga/nina/pull/18))
- Make the editor accessible beyond the pixels ([#23](https://github.com/bugabinga/nina/pull/23))
- Show what Nina drew, why, and what a change would do ([#24](https://github.com/bugabinga/nina/pull/24))
- Keep clicks aligned with the workspace you see ([#27](https://github.com/bugabinga/nina/pull/27))
- Show composed text and keep prompts readable in narrow windows ([#31](https://github.com/bugabinga/nina/pull/31))
- Read the manual for your installed Nina without starting Neovim ([#33](https://github.com/bugabinga/nina/pull/33))
- Open files with nina and use the same command for offline replay ([#46](https://github.com/bugabinga/nina/pull/46))

## Fix

- Type each key once and use the first installed 'guifont' candidate ([#17](https://github.com/bugabinga/nina/pull/17))
- Protect unsaved edits when closing a split workspace ([#26](https://github.com/bugabinga/nina/pull/26))
- Keep prompts and completions readable in small windows ([#28](https://github.com/bugabinga/nina/pull/28))
- Keep text and clicks aligned while editing and scrolling ([#29](https://github.com/bugabinga/nina/pull/29))
- Keep sidebar keystrokes out of the editor and preserve Neovim mappings ([#30](https://github.com/bugabinga/nina/pull/30))
- Keep editing after cancelling quit and leave attached sessions intact ([#32](https://github.com/bugabinga/nina/pull/32))
- Keep pending commands on the visible buffer ([#37](https://github.com/bugabinga/nina/pull/37))
- Show why Neovim refused a buffer switch ([#38](https://github.com/bugabinga/nina/pull/38))
- Show the error behind collapsed command output ([#39](https://github.com/bugabinga/nina/pull/39))
- Keep selection instructions readable in narrow windows ([#40](https://github.com/bugabinga/nina/pull/40))
- Name each editor split after its displayed buffer ([#41](https://github.com/bugabinga/nina/pull/41))
- Stop reporting empty grid padding as missing text ([#42](https://github.com/bugabinga/nina/pull/42))
- Keep the selected tab visible when switching tabs in Neovim ([#43](https://github.com/bugabinga/nina/pull/43))
- Start sidebar keyboard navigation on the selected tab ([#44](https://github.com/bugabinga/nina/pull/44))
- Keep Nina responsive during bursts of keyboard input ([#45](https://github.com/bugabinga/nina/pull/45))

## Audit (not release notes)

- [#2](https://github.com/bugabinga/nina/pull/2)
- [#5](https://github.com/bugabinga/nina/pull/5)
- [#6](https://github.com/bugabinga/nina/pull/6)
- [#7](https://github.com/bugabinga/nina/pull/7)
- [#8](https://github.com/bugabinga/nina/pull/8)
- [#11](https://github.com/bugabinga/nina/pull/11)
- [#20](https://github.com/bugabinga/nina/pull/20)
- [#21](https://github.com/bugabinga/nina/pull/21)
- [#22](https://github.com/bugabinga/nina/pull/22)
- [#25](https://github.com/bugabinga/nina/pull/25)
- [#34](https://github.com/bugabinga/nina/pull/34)
- [#36](https://github.com/bugabinga/nina/pull/36)
- [#35](https://github.com/bugabinga/nina/pull/35)
- [#47](https://github.com/bugabinga/nina/pull/47)
- [#1](https://github.com/bugabinga/nina/pull/1) · internal setup before capture: `9a921b8e9cfdf3235641846bcc6b388ba0ae916d`
- [#3](https://github.com/bugabinga/nina/pull/3) · internal setup before capture: `0d6845893f6747afc523639dc5c2e6ce3893c288`

## Unclassified first-parent commits

None.
