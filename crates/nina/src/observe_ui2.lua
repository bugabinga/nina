-- FileType signals a possible replacement, not ownership. Plugins can use the
-- same filetype. Subscribe before taking the snapshot for late attachments.
local group = api.nvim_create_augroup('nina.ui2.' .. channel, {})
local function changed()
  if not publish() then
    api.nvim_del_augroup_by_id(group)
  end
end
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
  callback = changed,
})
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'cmdheight', 'messagesopt' },
  callback = changed,
})
changed()
