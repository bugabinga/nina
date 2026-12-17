-- User entry points for Nina's sidebar focus: :NinaSidebar and require('nina').sidebar.focus().
-- One bridge is shared by every Nina UI attached to this server. A request focuses the sidebar
-- of exactly one Nina UI; it never guesses between several. Nothing here maps a key.
local channel = ...
local api = vim.api
local KEY, COMMAND = 'nina.sidebar.bridge', 'NinaSidebar'

local bridge = package.loaded[KEY]
if type(bridge) ~= 'table' or bridge.version ~= 1 then
  bridge = { version = 1, channels = {} }

  -- Registered channels that are still attached UIs. A Nina that vanished without
  -- UILeave can't be a target, and non-Nina UIs (TUI, other GUIs) never are.
  function bridge.targets()
    local attached, found = {}, {}
    for _, ui in ipairs(api.nvim_list_uis()) do attached[ui.chan] = true end
    for chan in pairs(bridge.channels) do
      if attached[chan] then found[#found + 1] = chan end
    end
    return found
  end

  local function target()
    -- A prompt waiting for an answer keeps the keyboard. So does the command line.
    local mode = api.nvim_get_mode()
    if mode.blocking or mode.mode:find('^[rc]') then return false end
    local found = bridge.targets()
    if #found ~= 1 then
      vim.notify(#found == 0 and 'Nina: no Nina window is attached to this Nvim'
        or 'Nina: several Nina windows are attached; not focusing any sidebar',
        vim.log.levels.WARN)
      return false
    end
    return found[1]
  end

  function bridge.focus()
    local channel = target()
    if not channel then return false end
    -- Ex runs before the UI receives the command-line dismissal. Wait for Nvim to
    -- finish the command, but never redirect a pending request to a replacement UI.
    vim.schedule(function()
      if package.loaded[KEY] == bridge and target() == channel then
        -- ui2 schedules hiding the dialog that held a previous message (e.g. :write).
        -- Publish that dismissal before Nina checks for a still-active prompt.
        vim.cmd.redraw()
        vim.rpcnotify(channel, 'nina_sidebar_focus')
      end
    end)
    return true
  end

  bridge.module = { sidebar = { focus = bridge.focus } }
  bridge.command = function() bridge.focus() end
  package.loaded[KEY] = bridge
end

-- Ours only if it is still the exact callback we registered; the user may redefine it.
local function command_is_ours()
  local info = api.nvim_get_commands({ builtin = false })[COMMAND]
  return info ~= nil and info.callback == bridge.command
end

-- Never shadow a user's or plugin's own `nina` module, loaded or merely resolvable.
local function module_is_free()
  local loaded = package.loaded.nina
  if loaded ~= nil then return loaded == bridge.module end
  if package.preload.nina ~= nil then return false end
  if package.searchpath('nina', package.path) or package.searchpath('nina', package.cpath) then
    return false
  end
  return #api.nvim_get_runtime_file('lua/nina.lua', false) == 0
    and #api.nvim_get_runtime_file('lua/nina/init.lua', false) == 0
end

local status = {}
if command_is_ours() then
  status.command = 'shared'
elseif api.nvim_get_commands({ builtin = false })[COMMAND] == nil then
  api.nvim_create_user_command(COMMAND, bridge.command, { nargs = 0, bar = true, desc = 'Focus the Nina sidebar' })
  status.command = 'installed'
else
  status.command = 'preserved'
end
if package.loaded.nina == bridge.module then
  status.module = 'shared'
elseif module_is_free() then
  package.loaded.nina = bridge.module
  status.module = 'installed'
else
  status.module = 'preserved'
end

bridge.channels[channel] = true
local group = api.nvim_create_augroup('nina.sidebar.bridge.' .. channel, {})
-- A remote edit to the listed buffers can leave ext_tabline stale until the
-- next editor key. Picker keys stay local, so request the authoritative list
-- after the operation (including both halves of a rename). One redraw serves
-- every attached UI, even for a batch of buffer changes.
api.nvim_create_autocmd({ 'BufAdd', 'BufDelete' }, {
  group = group,
  callback = function()
    if bridge.refresh_pending then return end
    bridge.refresh_pending = true
    vim.schedule(function()
      bridge.refresh_pending = false
      if package.loaded[KEY] == bridge and next(bridge.channels) then
        api.nvim__redraw({ tabline = true })
      end
    end)
  end,
})
api.nvim_create_autocmd('UILeave', {
  group = group,
  callback = function()
    if vim.v.event.chan ~= channel then return end
    bridge.channels[channel] = nil
    api.nvim_del_augroup_by_id(group)
    -- Nvim removes the leaving UI before UILeave, so this also drops vanished channels.
    if #bridge.targets() > 0 or package.loaded[KEY] ~= bridge then return end
    bridge.channels = {}
    -- The last Nina left: remove only what is still ours.
    if command_is_ours() then api.nvim_del_user_command(COMMAND) end
    if package.loaded.nina == bridge.module then package.loaded.nina = nil end
    package.loaded[KEY] = nil
  end,
})
return status
