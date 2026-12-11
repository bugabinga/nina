# Protocol notes (Nvim v0.13.0)

Verified against tag v0.13.0 (commit 16d7f018…), unless marked ⚠.
Paths are relative to `reference/neovim/`. Line numbers are approximate; search for the function name.

## Model
- Buffer = in-memory text (lines). Window = viewport onto 1 buffer at a time. Tabpage = a set of windows (layout). — `runtime/doc/windows.txt`, `tabpage.txt`
- A buffer can be shown in 0..n windows across any tabs; the buffer list is global.
- There is always ≥ 1 tabpage (`:tabclose` on the last → E784). — `tabpage.txt`
- Buffer API handle == `bufnr()` → usable in `:b N`. — `api.txt` (Buffer ↔ bufnr)
- Tab handle is the **tab-ID** (stable), not the tab number. Ex commands use the tab number
  (= position, 1-based; changes on open/close/move). `nvim_tabpage_get_number()` converts. — `tabpage.txt` *tab-ID*
- `:buffer` loads into the current window of the current tab; it ignores `'switchbuf'`.
  `'switchbuf'` (usetab/newtab…) applies to `:sb*`, quickfix, `CTRL-W f`. — `windows.txt`, `options.txt`

## Grids & cells (`ext_linegrid`, `ext_multigrid`) — `runtime/doc/api-ui-events.txt`
- Cell = UTF-8 string (not 1 char). Wide chars take 2 cells; right half is `""`, never repeat-compressed.
- `grid_line` cells `[text, hl_id?, repeat?]`; omitted hl_id = previous one in the same call.
- Single monospace font model; no pixel sizes in the protocol. UI chooses cell size.
- Multigrid: one grid per window; UI may use **different font size per window** and may set grid size
  itself via `nvim_ui_try_resize_grid` (then the UI must keep it updated; (0,0) hands control back).
- `win_pos` = Nvim's tiled layout (advisory for the UI). `win_float_pos` has anchor, anchor_grid,
  anchor_row/col, zindex, compindex, screen_row/col. `win_external_pos` = separate top-level window.
- `win_viewport(grid, win, topline, botline, curline, curcol, line_count, scroll_delta)`; scroll_delta is
  meant for smooth scrolling. Updates in a batch belong to the *new* viewport even though win_viewport
  comes after them → keep old content separately while animating.
- `win_viewport_margins` = rows/cols of a window grid not part of the text viewport (winbar, float borders).
- `win_extmark` (marks with `ui_watched`) = stable buffer position the UI can hang things on.
- `grid_scroll(grid, top, bot, left, right, rows, cols)`: rows > 0 moves region up.
- `flush` = frame boundary.
- Legacy `ui-grid-old` (resize/put/cursor_goto/highlight_set…) is legacy; don't implement.

## What lives where (multigrid)
- **Statusline**: cells on **grid 1** (default grid), except floats with their own statusline.
  — `src/nvim/statusline.c` (`win_redr_custom`: `grid = wp->w_floating && !is_stl_global ? &wp->w_grid_alloc : &default_grid`)
- **Winbar**: top row(s) **inside the window's grid**; reported via `win_viewport_margins.top`.
  — `statusline.c` (`draw_winbar` → `grid_adjust(&wp->w_grid, …)` row -1)
- Vertical/horizontal separators: grid 1 cells.
- There is **no** `ext_statusline` / `ext_winbar`.

## Tabline (`ext_tabline`) — `statusline.c` `ui_ext_tabline_update()`
- Always the full state: `tabline_update(curtab, tabs[{tab,name}], curbuf, buffers[{buffer,name}])`.
- Tab `name` = name of the buffer in that tab's current window (`get_trans_bufname`: special name
  like `[No Name]`, else `b_fname` with `~` home-replace, made printable) → a path, can be long.
- `buffers` = only listed buffers (`'buflisted'`); `curbuf` may be missing from it (help, terminals…).
- With `ext_tabline` the update is sent before (and regardless of) `'showtabline'`; user `'tabline'`
  expressions are not evaluated. (`nvim_eval_statusline(…,{use_tabline=true})` ⚠ if ever needed.)
- No window→tab mapping, no modified flag, no tab cwd in the event.

## Tab switch & hidden grids — `src/nvim/window.c`, `drawscreen.c`
- `win_ui_flush()`: windows of non-current tabs get `win_hide(grid)` (not close/destroy).
- `enter_tabpage()` → `redraw_all_later(UPD_NOT_VALID)`: new tab fully redrawn.
- Grids are allocated/drawn only while their tab is current (`win_grid_alloc` during redraw of curtab)
  → a never-visited tab has sent no cells and no `win_pos`.
- Doc: "A window can be hidden and redisplayed without its grid being deallocated … e.g. when switching tabs."

## Highlights
- `hl_attr_define(id, rgb, cterm, info)`; `default_colors_set`.
- `hl_group_set(name, id)` maps **built-in** groups to attr ids — meant for UIs drawing their own
  widgets (TabLine, TabLineSel, TabLineFill, Pmenu*, StatusLine*, NormalFloat, FloatBorder, MoreMsg, Question…).
  Not sent for user-defined groups (`nvim_get_hl` ⚠ would be needed).
- 0.13: `nvim_set_hl` supports a `font` key; not seen in UI event attributes (⚠ not checked in source).
  Docs warn fonts must keep the default cell size.

## Popupmenu (`ext_popupmenu`) — `src/nvim/popupmenu.c`
- `popupmenu_show(items[word,kind,menu,info], selected, row, col, grid)`.
- Cmdline completion (wildmenu): `grid = -1` when `ext_cmdline` is active (anchor = external cmdline).
  With ui2, `ext_cmdline` is on (via ui_attach) but the cmdline is a ui2 float → protocol doesn't say which grid.
- `ext_wildmenu` is deprecated (`deprecated.txt`): use ext_cmdline + ext_popupmenu.
- Right-click `PopUp` menu (`'mousemodel'` default `popup_setpos`, entries in `_core/defaults.lua`) goes through
  `pum_show_popupmenu()` → drawn as cells on its own grid, **not** externalized; Nvim loops on `vgetc()`.

## ui2 (`runtime/lua/vim/_core/ui2.lua`, `ui2/messages.lua`, `ui2/cmdline.lua`) ⚗ experimental
- Enabled with `require('vim._core.ui2').enable({...})`; "intended to replace the builtin message + cmdline presentation".
- Subscribes via `vim.ui_attach(ns, {ext_messages=true, set_cmdheight=false})` and its callback returns `true`.
- `src/nvim/ui.c ui_call_event()`: if a Lua callback handled the event, it is **not** sent to remote UIs.
  ext flags = (AND over remote UIs) OR (any Lua callback) — `ui_refresh()`, `ui_cb_ext`.
  → With ui2 the GUI never gets `msg_*`/`cmdline_*`; it gets ui2's floats as cells.
- 4 windows, `zindex = 201 - i`: cmd 200, dialog 199, msg 198, pager 197 (comment: kZIndexMessages < cmd < kZIndexCmdlinePopupMenu). Implementation detail, not a contract.
- Routing: `msg.targets` (string or table by kind/trigger/id-pattern; default `'cmd'`).
- `'messagesopt'`: `timeout:` (ui2 msg window, default 4000 ms), `maxheight:` (% of 'lines' for expanded cmdline, default 50, collapsed with `[+x]` spill), `pager:{key}`, `history:`.
- `msg_history_show` (`:messages`, `g<`) → `set_pos('pager', true)` → **pager is entered (focused)**.
  Pager closes with buffer-local `q` (`<Cmd>wincmd c<CR>`). A shown-but-not-entered pager is dismissed on next key (`cmd_on_key`).
- Dialog window: paging keys handled in `dialog_on_key` (PageUp/Down, Up/Down, Home/End…).
- `'cmdheight'=0` → cmd window hidden when idle; ≥1 → always present (renders blank when idle).

## Dialogs / prompts
- `confirm()` choices `"&Yes\n&No\n&Cancel"` are formatted by Nvim as `[Y]es, (N)o, (C)ancel: ` (default in []). — `vimfn.txt`
- 0.13: `:tselect`, `z=`, `:recover`, `:browse oldfiles` delegate to `vim.ui.select()`. — `news.txt`
- Under ui2 these appear in the dialog window as cells.

## Global events
- `mode_info_set` (cursor shapes per mode; use `attr_id`, not deprecated `hl_id`), `mode_change`.
- `busy_start/stop` (stop drawing the cursor), `bell`, `visual_bell` (`'belloff'` default `all`),
  `set_title`, `mouse_on/off`, `option_set` (guifont, linespace, …), `chdir`, `flush`.
- Input back to Nvim: `nvim_input`, `nvim_input_mouse(button, action, mods, grid, row, col)`,
  `nvim_ui_try_resize`, `nvim_ui_try_resize_grid`.

## 0.13 news relevant to UIs — `news.txt`
- `--remote-ui`/TUI reject server-to-client API calls by default (only UI events).
- `msg_show.completion` → `msg_show.progress`.
- `vim.ui.img`, `nvim_open_win` zindex affects dimmed cursor for unfocused floats over the cursor.
