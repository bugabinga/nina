-- mode_change omits MODE_LANGMAP. In particular, ':' has no backing option
-- for Ctrl-^ (ex_getln.c:command_line_toggle_langmap).
local channel = ...
local api = vim.api
local version = vim.version()
local ok, state = pcall(function()
  -- Private v0.13.0 ABI (state.c and state_defs.h), not a portable API.
  if version.major ~= 0 or version.minor ~= 13 or version.patch ~= 0 then return end
  local ffi = require('ffi')
  ffi.cdef('int get_real_state(void);')
  return ffi.C.get_real_state
end)

local function active()
  if ok and state then return bit.band(state(), 0x20) ~= 0 end
  -- Builds without LuaJIT or exported symbols: only infer backed modes.
  local mode = api.nvim_get_mode().mode:sub(1, 1)
  if mode == 'i' or mode == 'R' then return vim.bo.iminsert == 1 end
  if mode ~= 'c' then return false end
  local kind = vim.fn.getcmdtype()
  if kind ~= '/' and kind ~= '?' and kind ~= '@' then return false end
  local search = vim.bo.imsearch
  return search == 1 or (search == -1 and vim.bo.iminsert == 1)
end

local group = api.nvim_create_augroup('nina.language_map.' .. channel, {})
local ns = api.nvim_create_namespace('')
local last, pending, detached
local function publish()
  pending = false
  if detached then return end
  local value = active()
  if value ~= last then
    last = value
    vim.rpcnotify(channel, 'nina_language_map', value)
  end
end

-- on_key runs after mapping but before execution. Sample after Nvim handles
-- the toggle (which may be a no-op), at most one scheduled read at a time.
local function refresh()
  if not pending then
    pending = true
    vim.schedule(publish)
  end
end
api.nvim_create_autocmd('ModeChanged', { group = group, callback = refresh })
vim.on_key(function(key)
  if key == '\030' then refresh() end
end, ns)
api.nvim_create_autocmd('UILeave', { group = group, callback = function()
  if vim.v.event.chan ~= channel then return end
  detached = true
  vim.on_key(nil, ns)
  api.nvim_del_augroup_by_id(group)
end })
publish()
