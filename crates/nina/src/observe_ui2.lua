-- FileType signals a possible replacement, not ownership. Plugins can use the
-- same filetype. Subscribe before taking the snapshot for late attachments.
local group = api.nvim_create_augroup('nina.ui2.' .. channel, {})
-- Keep focus order local to this attachment. No RPC traffic on focus changes.
local key = 'nina.sidebar.' .. channel
local history = { tabs = {}, windows = {} }
package.loaded[key] = history
local visit = 0
local function remember()
  visit = visit + 1
  history.tabs[api.nvim_get_current_tabpage()] = visit
  history.windows[api.nvim_get_current_win()] = visit
end
remember()
api.nvim_create_autocmd('WinEnter', { group = group, callback = remember })
api.nvim_create_autocmd('WinClosed', {
  group = group,
  callback = function(event) history.windows[tonumber(event.match)] = nil end,
})
api.nvim_create_autocmd('TabClosed', {
  group = group,
  callback = function()
    for tab in pairs(history.tabs) do
      if not api.nvim_tabpage_is_valid(tab) then history.tabs[tab] = nil end
    end
  end,
})
local function cleanup()
  package.loaded[key] = nil
  api.nvim_del_augroup_by_id(group)
end
local function changed()
  if not publish() then cleanup() end
end
api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if vim.v.event.chan == channel then
      cleanup()
    end
  end,
})
api.nvim_create_autocmd('FileType', {
  group = group,
  pattern = { 'cmd', 'dialog', 'msg', 'pager' },
  callback = changed,
})
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'cmdheight', 'messagesopt', 'laststatus' },
  callback = changed,
})
-- ext_popupmenu doesn't include layout options. Opening reads cover startup
-- and missed events; send changes without closing or reopening the menu.
local function popup_option(name)
  vim.rpcnotify(channel, 'nina_popup_option', name, vim.o[name])
end
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'pumheight', 'pumwidth', 'pummaxwidth', 'pumborder', 'fillchars' },
  callback = function(event) popup_option(event.match) end,
})
api.nvim_create_autocmd('ColorScheme', {
  group = group,
  callback = function()
    if vim.o.pumborder == 'shadow' then popup_option('pumborder') end
  end,
})
changed()
