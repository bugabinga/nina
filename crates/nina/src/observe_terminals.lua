-- Read only buffer/job metadata; the terminal implementation and its input stay in Nvim.
local channel = ...
local api = vim.api
local group = api.nvim_create_augroup('nina.terminals.' .. channel, {})
local known, early_exits = {}, {}
local title_timer, progress_timer
local pending_progress, progress_order = {}, 0
local active = true

local function flush_progress()
  if not active or not next(pending_progress) then return end
  local batch = vim.tbl_values(pending_progress)
  pending_progress = {}
  table.sort(batch, function(a, b) return a[4] < b[4] end)
  for _, update in ipairs(batch) do
    vim.rpcnotify(channel, 'nina_terminal', update[1], 'progress', update[2], update[3])
  end
end

local function send(buf, event, ...)
  if not active then return end
  -- A later observation ends the coalescing interval, even on another buffer.
  flush_progress()
  vim.rpcnotify(channel, 'nina_terminal', buf, event, ...)
end

local function bounded(text)
  -- Truncate by bytes before RPC, discarding a possibly incomplete final UTF-8 character.
  if #text <= 768 then return text end
  return (text:sub(1, 768):gsub('[\192-\255][\128-\191]*$', ''))
end

local function title(buf, terminal)
  local ok, value = pcall(api.nvim_buf_get_var, buf, 'term_title')
  value = ok and type(value) == 'string' and value or ''
  -- Nvim initializes b:term_title with the buffer name. Prefer the tabline's
  -- live label if no terminal title has replaced that initial name.
  value = value ~= terminal.initial_name and bounded(value) or ''
  if value ~= terminal.title then
    terminal.title = value
    send(buf, 'title', value)
  end
end

local function remove(buf)
  early_exits[buf] = nil
  if not known[buf] then return end
  known[buf] = nil
  pending_progress[buf] = nil
  send(buf, 'removed')
  if not next(known) and title_timer then
    vim.fn.timer_stop(title_timer)
    title_timer = nil
  end
end

local function observe(buf, opening)
  if not active then return end
  if not api.nvim_buf_is_valid(buf) then
    remove(buf)
    return
  end
  if api.nvim_get_option_value('buftype', { buf = buf }) ~= 'terminal' then
    if known[buf] then remove(buf) end
    return
  end
  if known[buf] and not opening then return end

  local terminal = { initial_name = api.nvim_buf_get_name(buf), title = '' }
  -- An existing terminal may have emitted OSC 133 C before we subscribed.
  terminal.accept_result = not opening
  known[buf] = terminal
  pending_progress[buf] = nil
  local job = api.nvim_get_option_value('channel', { buf = buf })
  local info = job > 0 and api.nvim_get_chan_info(job) or {}
  -- nvim_open_term() also emits TermOpen, but its channel does not own a process.
  local has_job = info.stream == 'job' and info.mode == 'terminal' and info.buf == buf
  terminal.has_job = has_job
  local early = early_exits[buf]
  early_exits[buf] = nil
  local exit = has_job and ((early and early.job == job and early.status) or info.exitcode)
  terminal.closed = type(exit) == 'number' and exit >= 0
  send(buf, opening and has_job and not terminal.closed and 'opened-live' or 'opened')
  if terminal.closed then send(buf, 'exit', exit) end
  title(buf, terminal)
  if not title_timer then
    -- OSC 0/2 are consumed by libvterm; Nvim exposes the title via b:term_title,
    -- not a redraw or TermRequest. One bounded-cadence read for tracked terminals.
    title_timer = vim.fn.timer_start(200, function()
      for handle, entry in pairs(known) do
        if api.nvim_buf_is_valid(handle) then title(handle, entry) else remove(handle) end
      end
    end, { ['repeat'] = -1 })
  end
  if not opening and has_job and not terminal.closed then
    -- Optional late-attachment read, never a polling job wait. jobwait(0) can
    -- run autocmds, so do not apply the result to a changed terminal instance.
    local status = info.exitcode
    if status == nil or status < 0 then status = vim.fn.jobwait({job}, 0)[1] end
    if known[buf] ~= terminal or terminal.closed then return end
    if status == -1 then send(buf, 'live')
    elseif status >= 0 then
      terminal.closed = true
      send(buf, 'exit', status)
    end
  end
end

-- OSC 9;4 progress updates can arrive much faster than frames. Coalesce only
-- progress, in order of last update. Boundaries, exits and attention never wait.
local function progress(buf, state, percent)
  progress_order = progress_order + 1
  pending_progress[buf] = { buf, state, percent or vim.NIL, progress_order }
  if not progress_timer then
    progress_timer = vim.fn.timer_start(50, function()
      progress_timer = nil
      flush_progress()
    end)
  end
end

local function notified(buf, terminal)
  if not terminal.unread and buf ~= api.nvim_get_current_buf() then
    terminal.unread = true
    send(buf, 'attention')
  end
end

api.nvim_create_autocmd('TermRequest', {
  group = group,
  callback = function(event)
    local buf, terminal = event.buf, known[event.buf]
    if not terminal or terminal.closed then return end
    local sequence = event.data and event.data.sequence
    if type(sequence) ~= 'string' then return end
    -- Only TermRequest, never buffer contents. Don't transmit the OSC payload,
    -- except bounded title/directory metadata read for display.
    local osc, first = sequence:sub(1, 8):match('^\027%](%d+)();')
    if not osc then return end
    local payload = sequence:sub(first + 1, first + 4096)
    if osc == '7' then
      local host, path = payload:match('^file://([^/]*)(/.*)$')
      if not path then return end
      path = path:gsub('%%(%x%x)', function(hex) return string.char(tonumber(hex, 16)) end)
      if host ~= '' and host ~= 'localhost' and host ~= vim.uv.os_gethostname() then
        path = host .. ':' .. path
      end
      path = bounded(path)
      if path ~= terminal.directory then
        terminal.directory = path
        send(buf, 'directory', path)
      end
    elseif osc == '133' then
      local mark, suffix = payload:match('^([ABCD])(.*)$')
      if not mark or (suffix ~= '' and suffix:sub(1, 1) ~= ';') then return end
      -- B followed by D without C can mean aborted input, even with a status.
      local accept_result = terminal.accept_result
      terminal.accept_result = mark == 'C'
      if mark == 'C' then send(buf, 'command-start')
      elseif mark == 'D' then
        local status = tonumber(suffix:match('^;(%d%d?%d?)$') or '')
        if accept_result and status and status <= 255 then send(buf, 'command-finish', status)
        else send(buf, 'command-finish') end
      else send(buf, 'prompt') end
    elseif osc == '9' then
      if payload == '4' then
        progress(buf, 0)
      elseif payload:sub(1, 2) == '4;' then
        local state, tail = payload:match('^4;([0-4])(.*)$')
        if not state then return end
        local percent = tonumber(tail:match('^;(%d%d?%d?)$') or '')
        state = tonumber(state)
        if (tail == '' or percent) and (not percent or percent <= 100) and (state ~= 1 or percent) then
          progress(buf, state, percent)
        end
      elseif payload ~= '' and not payload:match('^%d+;') and not payload:match('^%d+$') then
        -- Only a text payload is a notification. ConEmu's OSC 9;n controls carry numeric
        -- subcodes (9;12 marks a prompt) and must not fabricate attention.
        notified(buf, terminal)
      end
    elseif osc == '777' and payload:match('^notify;[^;]+') then
      notified(buf, terminal)
    elseif osc == '99' then
      local metadata, text = payload:match('^([^;]*);(.+)$')
      if not metadata or not text then return end
      local kind, done = 'title', '1'
      for key, value in metadata:gmatch('([%a])=([^:]+)') do
        if key == 'p' then kind = value elseif key == 'd' then done = value end
      end
      -- Completed title/body notifications only. Ignore query, close, icon,
      -- actions and other controls; never reply to or act on their requests.
      if done == '1' and (kind == 'title' or kind == 'body') then notified(buf, terminal) end
    end
  end,
})

api.nvim_create_autocmd({ 'BufEnter', 'WinEnter', 'TabEnter' }, {
  group = group,
  callback = function()
    local buf = api.nvim_get_current_buf()
    local terminal = known[buf]
    if terminal and terminal.unread then
      vim.schedule(function()
        if known[buf] == terminal and api.nvim_get_current_buf() == buf and terminal.unread then
          terminal.unread = false
          send(buf, 'visited')
        end
      end)
    end
  end,
})

api.nvim_create_autocmd('TermOpen', {
  group = group,
  callback = function(event) observe(event.buf, true) end,
})
api.nvim_create_autocmd('TermClose', {
  group = group,
  callback = function(event)
    local terminal = known[event.buf]
    local status = vim.v.event.status
    if status == -1 then
      remove(event.buf)
    elseif type(status) == 'number' and status >= 0 then
      if terminal and terminal.has_job then
        terminal.closed = true
        send(event.buf, 'exit', status)
      elseif api.nvim_buf_is_valid(event.buf) and vim.bo[event.buf].buftype ~= 'terminal' then
        -- Nvim can deliver TermClose before TermOpen for a short-lived job.
        -- Associate the status with the job, not just the buffer handle.
        local job = vim.bo[event.buf].channel
        if job > 0 then early_exits[event.buf] = { job = job, status = status } end
      end
    end
  end,
})
api.nvim_create_autocmd('BufAdd', {
  group = group,
  callback = function(event) observe(event.buf) end,
})
api.nvim_create_autocmd('OptionSet', {
  pattern = 'buftype', group = group,
  callback = function() observe(api.nvim_get_current_buf()) end,
})
api.nvim_create_autocmd({ 'BufDelete', 'BufWipeout', 'BufUnload' }, {
  group = group,
  callback = function(event)
    local buf, terminal = event.buf, known[event.buf]
    if not terminal and not early_exits[buf] then return end
    -- BufDelete and BufWipeout also fire for renames. Inspect the result, not
    -- the pre-event. Never delete a replacement registered by TermOpen.
    vim.schedule(function()
      if known[buf] == terminal and (not api.nvim_buf_is_loaded(buf) or not vim.bo[buf].buflisted) then
        remove(buf)
      end
    end)
  end,
})
api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if vim.v.event.chan ~= channel then return end
    active = false
    if title_timer then vim.fn.timer_stop(title_timer) end
    if progress_timer then vim.fn.timer_stop(progress_timer) end
    known, early_exits, pending_progress = {}, {}, {}
    api.nvim_del_augroup_by_id(group)
  end,
})
for _, buf in ipairs(api.nvim_list_bufs()) do observe(buf) end
