-- Only sequence numbers leave the editor. No redraw or RPC timing is used.
vim.opt.guicursor = 'a:block-blinkon0'
vim.opt.laststatus = 0
vim.opt.ruler = false
vim.opt.showcmd = false
vim.opt.swapfile = false
local api = vim.api
local seq = 0
local rows, columns = 10, 30

local function warmup()
  -- First exercise both whole images, then independently label the pixels
  -- belonging to each edit with nine binary masks. Finally reset to all W.
  local lines = {''}
  for row = 0, rows - 1 do
    local line = {}
    for col = 1, columns do
      local index = row * columns + col
      local dark = seq < 8 and seq % 2 == 1
      if seq >= 8 and seq <= 16 then
        dark = math.floor(index / 2 ^ (seq - 8)) % 2 == 1
      end
      line[col] = dark and 'i ' or 'W '
    end
    lines[#lines + 1] = table.concat(line)
  end
  api.nvim_buf_set_lines(0, 0, -1, true, lines)
  assert(vim.deep_equal(api.nvim_buf_get_lines(0, 0, -1, true), lines))
end

local function apply()
  if seq <= 17 then
    warmup()
  else
    -- Keep every preceding edit visible, including when several inputs
    -- land in the same commit. Never infer an edit from its input alone.
    local index = seq - 18
    local row, col = 1 + math.floor(index / columns), 2 * (index % columns)
    assert(api.nvim_buf_get_text(0, row, col, row, col + 1, {})[1] == 'W')
    api.nvim_buf_set_text(0, row, col, row, col + 1, {'i'})
    assert(api.nvim_buf_get_text(0, row, col, row, col + 1, {})[1] == 'i')
  end
  assert(vim.fn.writefile({string.format('%03d', seq)}, vim.env.PROBE_APPLIED, 'a') == 0)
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
