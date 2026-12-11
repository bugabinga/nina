# Design spec (from the mockup sessions)

Reference implementation of every item: `mockup/index.html` (open in a browser; helper panel on the right,
"inspector" button overlays grid ids / roles). Search the mockup source for the section names below.

## 0. Architecture of the UI (as mocked)
- **Target UI** = what ships. **Helper** = devtools (event log, inspector, toggles). Never mix.
- Attach with: `ext_linegrid`, `ext_multigrid`, `ext_tabline`, `ext_popupmenu` (+ `rgb`). ui2 handles cmdline/messages.
- Render pipeline *of the mockup only*: Canvas2D → WebGL post-process (one fragment shader). This says nothing
  about the real app's architecture or tech, which is undecided.

## 1. Tabs & buffers — left sidebar (renderer-owned space; Nvim's grid area starts right of it)
- One **card per tab**: miniature of the tab's windows drawn from the **kept (possibly stale) grids** at their last
  `win_pos`; label below. Current tab card highlighted.
- Never-visited tab: **neutral empty box of the same size** (no text, no layout jump).
- Window→tab mapping is **inferred** ⚠: grids `win_hide`'d in the batch that changed `curtab` belonged to the previous tab;
  grids `win_pos`'d belong to curtab. (Alternative ⚠ API: `nvim_tabpage_list_wins`.)
- **Global buffer list** below the cards (it is unrelated to tabs).
- **Numbers**: tab number = index+1 (for `3gt`, `:3tabnext`), buffer number = handle (for `:b N`).
  Fixed-width right-aligned columns (2 / 4 digits), lowest emphasis.
- **Labels**: two levels, stable — basename + directory. The directory segments that distinguish the buffer from
  others with the same basename are emphasised (search from the file outward). If space runs out, collapse
  *unmarked* leading segments to `…/`; marked ones always stay. Basename too long → middle ellipsis keeping the extension.
  URI-like names (`term://`, `oil://`, `fugitive://`) are opaque: scheme as "dir", rest as name. Root-level file with peers → `./`.
- **Emphasis ladder** (opacity of TabLine fg mixed toward its bg, with min WCAG contrast): name 0.72 (≥4.5),
  unique segment 0.50 (≥3), rest 0.24 (≥1.8); current row lifts all levels (1.0/0.72/0.40) and gets `TabLineSel` bg.
  Colors: `TabLine`, `TabLineSel`, `TabLineFill` via `hl_group_set`; must work with a TabLine that has its own bg.
- Scrolls with the wheel when overflowing. Header row (fixed height) shows `set_title` text.
- Clicks: card → `nvim_set_current_tabpage`, buffer → `nvim_set_current_buf`.
- Icons: undecided (lean: filetype via `nvim_get_option_value('filetype')` ⚠ + our own icon set).

## 2. ui2 windows (identified by zindex ⚠) — each has its own presentation
| Role | Presentation | Animation (decorative) |
|---|---|---|
| cmd | box on the **cursor's line**, horizontally centered, fixed width (≤84 cols), horizontal scroll for long input; long output → expanded box (height ≤ maxheight, `[+N]`), dismissed on next key | grows out of the cursor cell; height changes animate |
| dialog | centered, background dimmed; content as cells (no parsing of `[Y]es`) | scale-up from center |
| msg | notification card top-right; never under the pager | slide-in + fade |
| pager | right sidebar, full height; **focused** state (cursor inside) shows accent edge + cursorline, peek state dimmed | slide in/out |
- Cmd origin = last cursor position in a window grid before cmdline mode.
- `cmdheight>=1`: idle blank cmd window is not presented (renderer choice; alternative: permanent bottom bar).
- Per-role font scale (multigrid permits): cmd 1.15, dialog 1.10, msg 0.90, pager 0.95, pum 1.0. Window font changes
  trigger `nvim_ui_try_resize` (don't animate those).

## 3. Popupmenu
- **Wildmenu (grid -1)**: attached directly under the cmd box, same background, seamless.
- **Insert completion (window grid)**: the completed word cells are highlighted in the menu bg and merged into the
  menu (grows out of the word). Fixed size while open (width = widest item seen, height ≤10 rows, scrollbar),
  flips above if no room. Columns word / kind (dimmer) / menu (dimmest). **Info panel** merged at the side,
  fixed size, shown only if any item has info.
- Colors: `Pmenu`, `PmenuSel`.

## 4. Floats from plugins/LSP (hover, diagnostics, signature help)
- Grow out of their **anchor cell** (from `win_float_pos` anchor_grid/row/col); the trigger cell stays visible and is
  joined to the panel by a stem (merged shape). Final position = Nvim's `screen_row/col`.
- Border cells are replaced by our own panel ⚠ heuristic: `win_viewport_margins` left/right > 0 ⇒ border
  (winbar only adds top). Colors `NormalFloat`, `FloatBorder`.
- On close: fade out using a copy of the last grid content.

## 5. Windows
- Grid 1 (statuslines, separators) drawn as cells under the window grids. Winbar as cells (margins tell us the rows).
- **Cursor** glides (≈85 ms), shape from `mode_info_set`; hidden while busy.
- **Nvim-driven scroll** (`PageDown`, `G`, `j` at edge): glide using `scroll_delta` with the old rows kept.
- **macOS-like pixel scrolling** (wheel/trackpad): pixel target chased by an exponential spring (τ 60 ms; 120 ms for
  big notches ≥1.5 rows); rubber band past the ends (resistance, max 4 rows, springs back after 90 ms idle);
  stop when the last line reaches the bottom (renderer choice). Whole lines are requested from Nvim when the
  position crosses a line (API ⚠ to decide, e.g. `nvim_win_call(win, normal! N<C-e>)`); Nvim's echo is not
  re-animated. Grids get **1 extra row** via `nvim_ui_try_resize_grid(grid, w, h+1)` for the partial line.
- External windows (`win_external_pos`): own frame (drag, close → `nvim_win_close`).

## 6. Shader effects (all protocol-driven; each toggleable)
| Effect | Source | Notes |
|---|---|---|
| cursor trail | cursor jump > 3 cells | 260 ms tapered streak |
| focus dim | current grid | other windows dimmed/desaturated; floats excluded; only with ≥2 windows |
| mode tint | `mode_change` + `MoreMsg`/`Question` colors | soft inner edge glow |
| elevation | zindex / role | soft shadows by layer |
| scroll fade | scrolling only | top/bottom edge fade |
| busy shimmer | `busy_start/stop` | diagonal light sweep; static bar if decorative motion off |
| bell ripple | `bell` | ring from cursor cell |
| change glow | `grid_line` diffs | not from `grid_scroll`-exposed rows; skip batch if >40% of grid or >6 rows; never in insert mode |
| typing ghost | insert mode: cursor advanced on same row + row changed | ghost 38% → after 300 ms debounce, colour sweeps in typing order (~80 ms + 14 ms/char, ≤300 ms), 1 px settle |
- Not explored in the mockup: text-rendering quality ideas (sharp scaling at any size, stem darkening/gamma) — need the real renderer.

## 7. Motion policy (future GUI config)
- `auto` (default): interactive always, decorative follows OS reduce-motion. `full`, `reduced` (interactive only), `none`.

## 8. Explicitly rejected
- Parsing cell content to build native buttons/segments.
- Deprecated protocol paths; supporting non-ui2 message/cmdline flow (for now).
- "Not seen yet" text in tab cards; layouts that resize per content change.
