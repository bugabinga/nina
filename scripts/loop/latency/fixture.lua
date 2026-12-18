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

-- A word and its bitwise complement identify a cumulative position.
-- Each viewport advance brings another encoded line into view.
local function word(position)
  local chars = {'zz'}
  for bit = 0, 17 do
    local one = math.floor(position / 2 ^ (bit % 9)) % 2 == 1
    if bit >= 9 then one = not one end
    chars[#chars + 1] = one and 'iz' or 'Wz'
  end
  return table.concat(chars)
end

local function prepare_word()
  local text = seq < 8 and 'zz' .. string.rep(seq % 2 == 1 and 'iz' or 'Wz', 18)
    or word(2 ^ (seq - 8))
  api.nvim_buf_set_lines(0, 0, -1, true, {text})
  assert(api.nvim_get_current_line() == text)
  mark()
end

local height
local function scroll()
  local steps = seq - 17
  if steps == 0 then
    -- The configured winbar can consume a grid row. Observe the actual
    -- complete viewport rather than assuming every grid row is text.
    api.nvim_buf_set_lines(0, 0, -1, true, vim.fn['repeat']({' '}, 600))
    vim.fn.winrestview({lnum=1, col=0, topline=1})
    height = vim.fn.line('w$')
    assert(height > 1 and height < 300)
    local lines = {}
    for i = 1, height + 300 do lines[i] = word(math.max(0, i - height)) end
    api.nvim_buf_set_lines(0, 0, -1, true, lines)
  end
  vim.fn.winrestview({lnum=steps + math.floor(height / 2), col=0, topline=steps + 1})
  assert(vim.fn.line('w0') == steps + 1 and vim.fn.line('w$') == steps + height)
  assert(vim.fn.getline(steps + height) == word(steps))
  mark()
end

local function complete()
  -- Advance past a real initial item before timing. Under 'noinsert' the
  -- first selection alone does not insert a completion word.
  -- Inspect the selected menu row itself, not just the inserted text. Its
  -- visible label has two guards and nine pairs of one bar and one space.
  -- This workload needs a visible menu. If disabled, enable it only for
  -- the disposable benchmark buffer, after recording the original options.
  local opts = vim.opt.completeopt:get()
  if not vim.tbl_contains(opts, 'menu') and not vim.tbl_contains(opts, 'menuone') then
    vim.opt_local.completeopt = vim.list_extend(opts, {'menuone'})
  end
  api.nvim_set_hl(0, 'PmenuSel', {fg='#00ffff', bg='#210000'})
  local choices = {{word='initial'}}
  for i = 0, 300 do
    local label = 'I'
    for bit = 0, 8 do
      label = label .. (math.floor(i / 2 ^ bit) % 2 == 1 and ' I' or 'I ')
    end
    choices[i+2] = {word=string.format('item%03d', i), abbr=label .. 'I'}
  end
  api.nvim_buf_set_lines(0, 0, -1, true, {''})
  local function selected()
    local info = vim.fn.complete_info({'mode', 'pum_visible', 'selected'})
    assert(info.mode == 'eval' and info.pum_visible == 1 and info.selected == seq - 16)
    assert(api.nvim_get_current_line() == choices[info.selected + 1].word)
    mark()
  end
  vim.keymap.set('i', 'x', '<C-n>', {buffer=true})
  vim.cmd('startinsert!')
  vim.schedule(function()
    vim.fn.complete(1, choices)
    local initial = vim.fn.complete_info({'selected'}).selected
    assert(initial == -1 or initial == 0)
    seq = seq - 1
    api.nvim_create_autocmd('CompleteChanged', {buffer=0, callback=function()
      if seq == 16 and vim.fn.complete_info({'selected'}).selected == 0 then return end
      seq = seq + 1
      selected()
    end})
    local advance = initial == -1 and '<C-n><C-n>' or '<C-n>'
    api.nvim_feedkeys(api.nvim_replace_termcodes(advance, true, false, true), 'n', false)
  end)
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
    local config, site = vim.fn.stdpath('config'), vim.fn.stdpath('data') .. '/site'
    assert(vim.env.MYVIMRC and vim.fs.dirname(vim.env.MYVIMRC) == config)
    assert(vim.uv.fs_access(config, 'R') and not vim.uv.fs_access(config, 'W'))
    assert(not vim.uv.fs_stat(site) or not vim.uv.fs_access(site, 'W'))
  else
    assert(profile == 'clean' and vim.tbl_contains(vim.v.argv, '--clean'))
  end
  local settings = {profile=profile, work=work, ui2=true, cmdheight=vim.o.cmdheight,
    showtabline=vim.o.showtabline, completeopt=vim.o.completeopt}
  assert(vim.fn.writefile({vim.json.encode(settings)}, journal .. '.settings') == 0)
  vim.opt.guicursor = 'a:block-blinkon0'
  vim.opt.swapfile = false
  -- Color belongs to the actual fixture glyphs, not an overlay on unrelated content.
  api.nvim_set_hl(0, 'ProbeFirst', {fg='#00ff00', bg='#66ff66', reverse=true})
  api.nvim_set_hl(0, 'ProbeSecond', {fg='#ff00ff', bg='#ff66ff', reverse=true})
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
  local function action()
    if work == 'editing' or work == 'split' then edit()
    elseif seq < 17 then prepare_word()
    elseif work == 'scrolling' then scroll()
    elseif work == 'completion' then complete()
    else error('unexpected workload') end
  end
  action()
  vim.keymap.set('n', 'x', function()
    seq = seq + 1
    action()
  end, {buffer=true})
  if work == 'split' then
    vim.keymap.set('n', 'x', function()
      seq = seq + 1
      edit()
    end, {buffer=api.nvim_win_get_buf(windows[1])})
  end
end

if profile == 'clean' then
  api.nvim_create_autocmd('UIEnter', {once=true, callback=function()
    require('vim._core.ui2').enable({})
  end})
end
-- Start once Nvim has entered, Nina is attached and ui2 is active, not after
-- a guessed delay. setup() still verifies the effective configuration.
local function ready()
  local ui = package.loaded['vim._core.ui2']
  return vim.v.vim_did_enter == 1 and #api.nvim_list_uis() > 0
    and type(ui) == 'table' and ui.cmd ~= nil and ui.msg ~= nil
end
local waited = 0
local function start()
  if ready() then return setup() end
  waited = waited + 5
  assert(waited < 10000, 'editor never became ready')
  vim.defer_fn(start, 5)
end
api.nvim_create_autocmd('VimEnter', {once=true, callback=function()
  vim.schedule(start)
end})
