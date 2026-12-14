#!/usr/bin/env python
#MISE description="Check the offline split-wide-grid fixture through the Nina CLI"

import os
import subprocess
from pathlib import Path

FIXTURE = (
    ".system/research/NINA-RESEARCH-JAUAO_7S-deterministic-testing-and-agent-tooling/"
    "assets/split-wide-grid.json"
)
COMMAND = "mise run --skip-tools replay:ci"
print(f"Replay fixture: {FIXTURE}\nReproduce from repository root: {COMMAND}", flush=True)
result = subprocess.run(["cargo", "test", "--locked", "-p", "nina-gpui", "--test", "cli_replay", "--", "--nocapture"])
if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
    status = "FAIL (see step log for first divergence or test error)" if result.returncode else "PASS"
    with Path(summary).open("a", encoding="utf-8") as output:
        output.write(f"### Offline CLI replay: {status}\n\nFixture: `{FIXTURE}`\n\nReproduce: `{COMMAND}`\n")
raise SystemExit(result.returncode)
