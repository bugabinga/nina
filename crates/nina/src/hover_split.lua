-- Paint can lag input. Check live state and enter the window in one RPC.
local win = ...
local api = vim.api
local mode = api.nvim_get_mode()
if not vim.o.mousefocus or mode.mode ~= 'n' or mode.blocking
    or vim.fn.getcmdwintype() ~= '' or vim.fn.pumvisible() ~= 0
    or win == api.nvim_get_current_win() or not api.nvim_win_is_valid(win)
    or api.nvim_win_get_tabpage(win) ~= api.nvim_get_current_tabpage() then
  return
end

local function tiled(id)
  local config = api.nvim_win_get_config(id)
  return config.relative == '' and not config.external and config.focusable and config.mouse
end

if tiled(0) and tiled(win) then
  api.nvim_set_current_win(win)
end
