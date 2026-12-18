#!/usr/bin/env python
#MISE description="Capture a live Neovim edit and verify offline CLI replay"

import subprocess

raise SystemExit(subprocess.run([
    "cargo", "test", "--locked", "-p", "nina-gpui", "--test", "live_replay", "--", "--nocapture",
]).returncode)
