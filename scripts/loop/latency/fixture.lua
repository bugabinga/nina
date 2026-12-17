-- Only sequence numbers leave the editor. No redraw or RPC timing is used.
vim.opt.guicursor = 'a:block-blinkon0'
vim.opt.laststatus = 0
vim.opt.ruler = false
vim.opt.showcmd = false
vim.opt.swapfile = false
local api = vim.api
local patterns = {string.rep('W', 48), string.rep('i', 48)}
local seq = 0
local function apply()
  local expected = patterns[1 + seq % 2]
  api.nvim_buf_set_lines(0, 0, -1, true, {'', expected})
  assert(api.nvim_buf_line_count(0) == 2 and api.nvim_buf_get_lines(0, 1, 2, true)[1] == expected)
  assert(vim.fn.writefile({tostring(seq)}, vim.env.PROBE_APPLIED, 'a') == 0)
end
api.nvim_create_autocmd('UIEnter', {once = true, callback = function()
  require('vim._core.ui2').enable({})
  -- High-contrast bands are part of the edit, not an overlay on an unrelated commit.
  api.nvim_set_hl(0, 'ProbeLight', {bg='#ffffff', fg='#000000'})
  api.nvim_set_hl(0, 'ProbeDark', {bg='#000000', fg='#ffffff'})
  vim.fn.matchadd('ProbeLight', 'W\\+')
  vim.fn.matchadd('ProbeDark', 'i\\+')
  apply()
end})
vim.keymap.set('n', 'x', function()
  seq = seq + 1
  apply()
end)
