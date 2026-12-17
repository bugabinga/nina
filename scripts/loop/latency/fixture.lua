-- Only verified outcome IDs and configuration checks leave Nvim.
local api = vim.api
local work, profile = vim.env.PROBE_WORK, vim.env.PROBE_PROFILE
local seq, windows = 0, {}
local journal = vim.env.PROBE_APPLIED
local function mark()
  assert(vim.fn.writefile({string.format('%03d', seq)}, journal, 'a') == 0)
end

local function calibration(index)
  if seq < 8 then return seq % 2 == 1 end
  return seq <= 16 and math.floor(index / 2 ^ (seq - 8)) % 2 == 1
end

local function warmup()
  -- Label every changing pixel with its edit ID using nine independent masks.
  for pane, window in ipairs(windows) do
    local buf = api.nvim_win_get_buf(window)
    local lines = {''}
    for row = 0, 10 / #windows - 1 do
      local line = {}
      for col = 1, 30 do
        local index = (row * 30 + col - 1) * #windows + pane
        line[col] = calibration(index) and 'i ' or 'W '
      end
      lines[#lines + 1] = table.concat(line)
    end
    api.nvim_buf_set_lines(buf, 0, -1, true, lines)
    assert(vim.deep_equal(api.nvim_buf_get_lines(buf, 0, -1, true), lines))
  end
end

local function edit()
  if seq <= 17 then
    warmup()
  else
    -- Keep preceding edits visible, including when inputs share a commit.
    local index = seq - 18
    if work == 'split' then
      local target = windows[1 + index % 2]
      assert(api.nvim_get_current_win() ~= target and #api.nvim_tabpage_list_wins(0) >= 2)
      api.nvim_set_current_win(target)
      assert(api.nvim_get_current_win() == target)
      index = math.floor(index / 2)
    end
    local row, col = 1 + math.floor(index / 30), 2 * (index % 30)
    assert(api.nvim_buf_get_text(0, row, col, row, col + 1, {})[1] == 'W')
    api.nvim_buf_set_text(0, row, col, row, col + 1, {'i'})
    assert(api.nvim_buf_get_text(0, row, col, row, col + 1, {})[1] == 'i')
  end
  mark()
end

local function setup()
  local ui = package.loaded['vim._core.ui2']
  assert(type(ui) == 'table' and ui.cmd and ui.msg and ui.cfg.enable ~= false)
  if profile == 'bugabinga' then
    assert(vim.g.colors_name == 'nugu' and package.loaded['mini.icons'])
    for _, path in ipairs({vim.fn.stdpath('config'), vim.fn.stdpath('data') .. '/site'}) do
      assert(vim.uv.fs_access(path, 'R') and not vim.uv.fs_access(path, 'W'))
    end
  else
    assert(profile == 'clean' and vim.tbl_contains(vim.v.argv, '--clean'))
  end
  local settings = {profile=profile, work=work, ui2=true, cmdheight=vim.o.cmdheight,
    showtabline=vim.o.showtabline, completeopt=vim.o.completeopt}
  assert(vim.fn.writefile({vim.json.encode(settings)}, journal .. '.settings') == 0)
  vim.opt.guicursor = 'a:block-blinkon0'
  vim.opt.swapfile = false
  -- Color belongs to the actual fixture glyphs, not an overlay on unrelated content.
  api.nvim_set_hl(0, 'ProbeFirst', {bg='#00ff00', fg='#001100'})
  api.nvim_set_hl(0, 'ProbeSecond', {bg='#ff00ff', fg='#110011'})
  windows[1] = api.nvim_get_current_win()
  if work == 'split' then
    vim.cmd('new')
    windows[2] = api.nvim_get_current_win()
    assert(api.nvim_win_get_buf(windows[1]) ~= api.nvim_win_get_buf(windows[2]))
  end
  for _, win in ipairs(windows) do
    api.nvim_win_call(win, function()
      vim.wo.wrap = false
      vim.fn.matchadd('ProbeFirst', 'W', 100)
      vim.fn.matchadd('ProbeSecond', 'i', 100)
    end)
  end
  edit()
  vim.keymap.set('n', 'x', function()
    seq = seq + 1
    edit()
  end)
end

if profile == 'clean' then
  api.nvim_create_autocmd('UIEnter', {once=true, callback=function()
    require('vim._core.ui2').enable({})
  end})
end
api.nvim_create_autocmd('VimEnter', {once=true, callback=function()
  vim.defer_fn(setup, 300)
end})
