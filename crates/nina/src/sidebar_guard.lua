-- Run in the same RPC turn as the switch. A pending operator survives an RPC
-- event and could otherwise apply its motion to the newly selected buffer.
local mode = vim.api.nvim_get_mode().mode
if mode:find('^[cr]') then return end
if mode:find('^no') then
  vim.api.nvim_echo({{'Finish or cancel the pending operator before switching.', 'WarningMsg'}}, true, {})
  return
end
