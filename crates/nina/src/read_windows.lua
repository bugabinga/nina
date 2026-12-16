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
      if vars['textDocument/hover'] == src then return 'hover' end
      if vars['textDocument/signatureHelp'] == src then return 'signature' end
      return 'lsp'
    end
  end
  return ''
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
    result[#result + 1] = { win, buf, api.nvim_buf_get_name(buf), kind(win, buf) }
  end
end
if refresh then publish() end
return result
