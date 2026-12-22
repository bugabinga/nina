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
local active = true
local function cleanup()
  active = false
  package.loaded[key] = nil
  api.nvim_del_augroup_by_id(group)
end
-- Nvim clamps a float to the screen only when no multigrid UI is attached
-- (src/nvim/winfloat.c: `if (!ui_has(kUIMultigrid))`). ui2 opens its windows
-- 10000 columns wide, so under Nina it would lay out, wrap and measure text at
-- 10000 columns. Apply the terminal's clamp, width only: remember the width
-- that was asked for and use min(asked, screen) whenever the window is
-- (re)opened or the screen resizes. Remove once Nvim clamps for multigrid UIs:
-- https://github.com/neovim/neovim/issues/33909
-- ui2/messages.lua sizes msg to its text after each write. Wait until that
-- write completes, then ask ui2 to recompute the height of the wrapped rows.
-- Keep its requested width intact for a subsequent screen expansion.
local watched, pending
local function fit_message()
  pending = false
  if not active then return end
  local ui = package.loaded['vim._core.ui2']
  local win = handle(ui, 'msg')
  if win == 0 then return end
  local config = api.nvim_win_get_config(win)
  if config.hide or config.relative == '' then return end
  local msg = ui.msg
  local width = type(msg) == 'table' and type(msg.msg) == 'table' and msg.msg.width
  if type(width) ~= 'number' or type(msg.set_pos) ~= 'function' then return end
  local fit = math.max(1, math.min(width, vim.o.columns))
  if api.nvim_win_get_width(win) ~= fit then
    api.nvim_win_set_config(win, { width = fit })
    msg.set_pos('msg')
  end
end
local function queue_fit()
  if not pending then
    pending = true
    vim.schedule(fit_message)
  end
end
local function watch_message(ui)
  local win = handle(ui, 'msg')
  if win == 0 then return end
  local buf = api.nvim_win_get_buf(win)
  if watched ~= buf then
    watched = buf
    api.nvim_buf_attach(buf, false, {
      on_lines = function()
        if not active or watched ~= buf then return true end
        queue_fit()
      end,
    })
  end
  queue_fit()
end
local asked = {}
local function fit_width(event)
  for win in pairs(asked) do
    if not api.nvim_win_is_valid(win) then asked[win] = nil end
  end
  local ui = package.loaded['vim._core.ui2']
  watch_message(ui)
  for _, role in ipairs({ 'cmd', 'dialog', 'pager' }) do
    local win = handle(ui, role)
    local config = win ~= 0 and api.nvim_win_get_config(win)
    if config and config.relative ~= '' then
      local border = type(config.border) == 'table' and config.border or {}
      local edges = 0
      for _, i in ipairs({ 4, 8 }) do
        local edge = border[i]
        if type(edge) == 'table' then edge = edge[1] end
        if edge ~= nil and edge ~= '' then edges = edges + 1 end
      end
      local screen = math.max(1, vim.o.columns - edges)
      local width = api.nvim_win_get_width(win)
      local seen = asked[win]
      if not seen or seen.set ~= width then
        -- Opened, recreated or resized by someone else: that is the new request.
        seen = { asked = width }
        asked[win] = seen
      end
      local fit = math.min(seen.asked, screen)
      if fit ~= width then
        api.nvim_win_set_config(win, { width = fit })
        -- Input can reach Nvim before our first clamp. Only remeasure output
        -- ui2 already expanded, never a prompt or a collapsed error.
        -- FileType can run while cmd_on_key is still replacing a dismissed window.
        if role == 'cmd' and not config.hide and (not event or event.event == 'VimResized')
            and type(ui.msg) == 'table'
            and ui.msg.cmd_on_key and type(ui.msg.set_pos) == 'function' then
          ui.msg.set_pos('cmd')
        end
      end
      seen.set = fit
    end
  end
end
local function changed(event)
  fit_width(event)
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
api.nvim_create_autocmd('VimResized', { group = group, callback = fit_width })
-- ext_popupmenu doesn't include layout options. Opening reads cover startup
-- and missed events; send changes without closing or reopening the menu.
local function popup_option(name)
  vim.rpcnotify(channel, 'nina_popup_option', name, vim.o[name])
end
api.nvim_create_autocmd('OptionSet', {
  group = group,
  pattern = { 'pumheight', 'pumwidth', 'pummaxwidth', 'pumborder', 'rightleft', 'fillchars' },
  callback = function(event) popup_option(event.match) end,
})
api.nvim_create_autocmd('ColorScheme', {
  group = group,
  callback = function()
    if vim.o.pumborder == 'shadow' then popup_option('pumborder') end
  end,
})
changed()
