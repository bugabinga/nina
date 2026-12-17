-- Resolve against live Nvim windows in the same RPC turn as activation. Never
-- use tab previews: windows can move, close or change buffers behind our back.
local buffer, channel = ...
local api = vim.api

-- Sidebar policy only. Return nil for a buffer with no usable view. Strict
-- comparisons preserve nvim_list_wins() order for ties (e.g. on late attach).
local function preferred_window(history)
  local current = api.nvim_get_current_tabpage()
  local best, best_tab, best_win = nil, -1, -1
  for _, win in ipairs(api.nvim_list_wins()) do
    if api.nvim_win_get_buf(win) == buffer then
      local cfg = api.nvim_win_get_config(win)
      if cfg.focusable and not cfg.hide then
        local tab = api.nvim_win_get_tabpage(win)
        local tab_rank = tab == current and math.huge or history.tabs[tab] or 0
        local win_rank = history.windows[win] or 0
        if tab_rank > best_tab or (tab_rank == best_tab and win_rank > best_win) then
          best, best_tab, best_win = win, tab_rank, win_rank
        end
      end
    end
  end
  return best
end

local function activate()
  -- A valid handle can outlive its row, including a terminal still running.
  if buffer <= 0 or not api.nvim_buf_is_valid(buffer) or not vim.bo[buffer].buflisted then
    error('Buffer no longer listed. Nothing activated.', 0)
  end
  if api.nvim_get_mode().mode:sub(1, 1) == 'c' then return end
  if api.nvim_get_current_buf() == buffer then return end
  local history = package.loaded['nina.sidebar.' .. channel] or { tabs = {}, windows = {} }
  local win = preferred_window(history)
  if win then
    api.nvim_set_current_win(win)
  else
    api.nvim_set_current_buf(buffer)
  end
end

-- A refused switch must not fall through to replacing a different window.
local ok, err = pcall(activate)
if not ok then api.nvim_echo({{tostring(err), 'ErrorMsg'}}, true, {}) end
