# First prompt for Claude Code (paste as-is)

Context: this repo starts a GPU-rendered Neovim GUI. All design work so far happened in an interactive mockup
(`mockup/index.html`). **Architecture and tech stack are deliberately undecided — do not presume any.**

1. Run `scripts/fetch-nvim-ref.sh`. Read `CLAUDE.md`, then `docs/design.md`, `docs/protocol-notes.md`,
   `docs/open-questions.md`. Open `mockup/index.html` in a browser (helper panel + inspector explain what you see).
2. Spot-check 5 claims in `docs/protocol-notes.md` against `reference/neovim` and report mismatches.
3. Write no app code. Summarise back to me, briefly: what you understood the product to be, the ground rules,
   and the list of decisions that must be made before development (from `docs/open-questions.md` plus anything you
   find missing). Then ask me how I want to proceed.
