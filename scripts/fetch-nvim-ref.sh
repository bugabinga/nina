#!/usr/bin/env sh
# Fetch the Neovim v0.13.0 reference (docs + the source files the design notes cite) into reference/neovim.
# Sparse, blobless clone: small and fast. Commit used for the notes: 16d7f0183c8213197910de9c444f7e918d30cf30
set -eu
cd "$(dirname "$0")/.."
rm -rf reference/neovim
git clone -q --depth 1 --branch v0.13.0 --filter=blob:none --sparse https://github.com/neovim/neovim.git reference/neovim
cd reference/neovim
git sparse-checkout set --no-cone \
  /runtime/doc/ \
  /src/nvim/api/ui_events.in.h \
  /src/nvim/ui.c /src/nvim/statusline.c /src/nvim/drawscreen.c /src/nvim/window.c /src/nvim/popupmenu.c /src/nvim/mouse.c \
  /runtime/lua/vim/_core/ui2.lua /runtime/lua/vim/_core/ui2/ \
  /runtime/lua/vim/_core/defaults.lua
git log -1 --format='reference at %H (%cd)'
