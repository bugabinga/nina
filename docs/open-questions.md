# Open questions, heuristics, risks

## Decide first (blocking real development)
- [ ] Language, GPU/graphics stack, windowing, text shaping & rasterization, RPC client — **undecided; don't presume.**
- [ ] Process model: spawn `nvim --embed` vs attach to a server (`--remote-ui`, `:connect`, `:detach`).
- [ ] Target platforms (macOS / Linux / Windows).

## Heuristics in use (⚠ verify against a real Nvim, replace if a protocol path exists)
- ui2 window roles by zindex (200/199/198/197). Also: cursor-in-grid during cmdline mode ⇒ cmd window.
- Which grid `popupmenu_show(grid=-1)` anchors to under ui2 (needs the ui2 cmd window).
- Window→tab mapping from `win_hide`/`win_pos` batches at tab switch.
- Float border detection: margins left/right > 0.
- Change glow thresholds (40% of grid, >6 rows).
- Typing detection (cursor advanced on same row + row changed, insert mode).

## Unverified behaviour (mockup fakes it)
- Real ui2 float sizes/positions; message timing; pager scrolling/focus details; expanded-cmdline sizing.
- Grid with 1 extra row: Nvim thinks the window is 1 line taller → cursor/`scrolloff` may land on the partial row;
  renderer must correct the pixel offset. Best API for "scroll N lines" from the UI.
- Attr ids after `:colorscheme`: may be redefined → kept grids of hidden tabs may show wrong colours until revisited.
- `option_set` coverage (which UI options are sent when), `guifont` family handling.
- Whether ext_tabline updates fire for every relevant change (rename, `:file`, cwd change → relative names).
- Statusline cells on grid 1 under multigrid in all `laststatus` modes; global statusline row.
- Performance of real `grid_line` traffic (mockup event log shows it can be heavy).

## Open design items
- Buffer icons (filetype source + icon set).
- `cmdheight>=1` presentation (hide idle bar vs permanent bar).
- Where ui2 messages in the cmd window go after the cmdline closes (stay at cursor line vs card).
- Right-click menu: rebuild from `menu_get('PopUp')` + `:emenu` ⚠, or leave as cells.
- Tab card scaling beyond ~5 tabs (wall of cards).
- Narrow screens: dialog/cmd widths clip long prompts.
- Busy shimmer and bell ripple must also honour reduce-motion everywhere (mockup gates them; re-check).
