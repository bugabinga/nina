-- Recheck the live tab and its visibility in the RPC turn that switches it.
local tab = ...
local api = vim.api
local function activate()
  if tab <= 0 or not api.nvim_tabpage_is_valid(tab) then
    error('Tab closed. Nothing activated.', 0)
  end
  if vim.o.showtabline == 0 or (vim.o.showtabline == 1 and #api.nvim_list_tabpages() < 2) then
    error('Tab hidden. Nothing activated.', 0)
  end
  if api.nvim_get_mode().mode:sub(1, 1) == 'c' then return end
  api.nvim_set_current_tabpage(tab)
end

-- RPC notifications have no reply. Surface refusals in the originating editor.
local ok, err = pcall(activate)
if not ok then api.nvim_echo({{tostring(err), 'ErrorMsg'}}, true, {}) end
