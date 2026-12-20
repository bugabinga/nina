-- Shared by the subscription and the asynchronous window lookup.
local api = vim.api
local channel, windows = ...
local function handle(ui, role)
  local win = type(ui) == 'table' and type(ui.wins) == 'table' and ui.wins[role]
  if type(win) == 'number' and win > 0 and api.nvim_win_is_valid(win)
      and type(ui.bufs) == 'table' and api.nvim_win_get_buf(win) == ui.bufs[role] then
    return win
  end
  return 0
end
local function publish()
  local ui = package.loaded['vim._core.ui2']
  return pcall(vim.rpcnotify, channel, 'nina_ui2',
    handle(ui, 'cmd'), handle(ui, 'dialog'), handle(ui, 'msg'), handle(ui, 'pager'),
    vim.o.cmdheight, vim.o.messagesopt, vim.o.laststatus)
end
