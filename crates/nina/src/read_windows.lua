-- Read metadata without entering a window. Only identify builtin LSP previews
-- when both ends of Nvim's private source-buffer association agree.
local function kind(win, buf)
  local wt = vim.fn.win_gettype(win)
  if wt == 'quickfix' or wt == 'loclist' or wt == 'preview' or wt == 'command' then
    return wt
  end
  local bt = vim.bo[buf].buftype
  if bt == 'help' or bt == 'terminal' then return bt end
  if wt == 'popup' then
    local vars = vim.w[win]
    local src = vars.lsp_floating_bufnr
    if type(src) == 'number' and src > 0 and api.nvim_buf_is_valid(src)
        and vim.b[src].lsp_floating_preview == win then
      if vars['textDocument/hover'] == src then return 'hover', src end
      if vars['textDocument/signatureHelp'] == src then return 'signature', src end
      return 'lsp'
    end
  end
  return ''
end

-- A reciprocal buffer marker identifies the role, not the originating split.
-- Use the configured relative window and an exact cursor anchor, not buffer search.
local function inspection(win, src)
  if not src then return false end
  local cfg = api.nvim_win_get_config(win)
  local parent = cfg.relative == 'win' and cfg.win
  if not parent or not api.nvim_win_is_valid(parent)
      or api.nvim_win_get_buf(parent) ~= src
      or api.nvim_win_get_config(parent).relative ~= '' then return false end
  local cursor = api.nvim_win_get_cursor(parent)
  local pos = vim.fn.screenpos(parent, cursor[1], cursor[2] + 1)
  local origin = api.nvim_win_get_position(parent)
  if pos.row == 0 or pos.col == 0 then return false end
  local row, col = pos.row - origin[1] - 1, pos.col - origin[2] - 1
  if cfg.row ~= row + (cfg.anchor:sub(1, 1) == 'N' and 1 or 0)
      or cfg.col ~= col + (cfg.anchor:sub(2, 2) == 'E' and 1 or 0) then return false end
  local info = vim.fn.getwininfo(parent)[1]
  if not info or info.topline < 1 then return false end
  local height = api.nvim_win_get_height(parent)
  local text = api.nvim_win_text_height(parent, {start_row=info.topline - 1, max_height=height})
  return {parent, src, row, col, info.topline - 1, text.all, height}
end

local ui = package.loaded['vim._core.ui2']
local roles = type(ui) == 'table' and ui.wins
local result, refresh = {}, false
local function owned(win)
  if type(roles) ~= 'table' then return false end
  for role, candidate in pairs(roles) do
    if candidate == win then
      -- FileType may have been suppressed, or the window may now show a foreign buffer.
      refresh = true
      return handle(ui, role) == win
    end
  end
  return false
end
for _, win in ipairs(windows) do
  if api.nvim_win_is_valid(win) and not owned(win) then
    local buf = api.nvim_win_get_buf(win)
    local role, source = kind(win, buf)
    result[#result + 1] = { win, buf, api.nvim_buf_get_name(buf), role, inspection(win, source) }
  end
end
if refresh then publish() end
return result
