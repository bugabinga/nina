-- FileType is a wakeup, not proof of ownership. Nvim may reuse a buffer in a
-- replacement window, and plugins may choose the same filetype or z-index.
local channel, subscribe = ...
local api = vim.api
local group

local function publish()
  local ui = package.loaded['vim._core.ui2']
  local function handle(role)
    local win = type(ui) == 'table' and type(ui.wins) == 'table' and ui.wins[role]
    if type(win) == 'number' and win > 0 and api.nvim_win_is_valid(win)
        and type(ui.bufs) == 'table' and api.nvim_win_get_buf(win) == ui.bufs[role] then
      return win
    end
    return 0
  end
  local ok = pcall(vim.rpcnotify, channel, 'nina_ui2',
    handle('cmd'), handle('dialog'), handle('msg'), handle('pager'),
    vim.o.cmdheight, vim.o.messagesopt)
  if group and not ok then
    api.nvim_del_augroup_by_id(group)
  end
end

if subscribe then
  group = api.nvim_create_augroup('nina.ui2.' .. channel, {})
  api.nvim_create_autocmd('UILeave', {
    group = group,
    callback = function()
      if vim.v.event.chan == channel then
        api.nvim_del_augroup_by_id(group)
      end
    end,
  })
  api.nvim_create_autocmd('FileType', {
    group = group,
    pattern = { 'cmd', 'dialog', 'msg', 'pager' },
    callback = publish,
  })
  api.nvim_create_autocmd('OptionSet', {
    group = group,
    pattern = { 'cmdheight', 'messagesopt' },
    callback = publish,
  })
end
-- Subscribe before taking the snapshot, including windows created before attach.
publish()
