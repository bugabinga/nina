---
name: ui-driver
description: Inspect, operate, or verify desktop applications through native accessibility APIs.
---

# UI driver

- Run `uv run --isolated --no-project --script scripts/drive.py --help` from this skill directory.
- Target one authorized process by PID.
- Inspect roles, states and actions before acting.
- Require exactly one match before mutation.
- Read text only when needed and authorized.
- Verify each action through fresh observable state, not its return value.
- Report absent nodes, unsupported actions and ambiguous targets explicitly.
- Never compensate with app-specific APIs, inferred controls or coordinate clicks.
- For multi-step checks, write a scenario instead of chaining CLI calls; see [scenarios](references/scenarios.md).
- Keep one-off scenarios in OS temp space; commit the ones worth rerunning under `scripts/scenarios/`.
- When a failure's cause is not obvious, stop and attribute it: see [attribution](references/attribution.md).
- Before changing the scripts, hold them to [api](references/api.md): free state, batching, errors that teach.
