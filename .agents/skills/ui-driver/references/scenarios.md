# Scenarios

A scenario runs many steps against one process in one session and reports each step.
The one-shot CLI stays the primitive; a scenario composes it without paying the
interpreter startup per step.

## Layout

- `scripts/scenario.py`: runner and `Scenario` API.
- `scripts/scenarios/<topic>/<name>.py`: persisted scenarios, importable by name.
- Ephemeral checks: any `.py` file in OS temp space with the same shape.

Name a scenario after what it proves, not after a size or a mood
(`generic/actionable-controls`, `nina/accessibility`), so the report reads as a claim.

## Shape

```python
def run(s):
    s.step("what this step proves")
    s.act("activate", role="tab", name="Settings")
    s.wait(role="tab", name="Settings", state="selected")
```

Rules the API enforces:

- Each observation takes a fresh snapshot; a snapshot that changes mid-read is retried, never trusted partially.
- `act` dispatches one advertised action and returns what was seen before; a following `wait` or `tree` is the confirmation.
- Selectors are exact `role`, `name` and `path`; several matches fail as ambiguous, none as missing.
- A failing `check` stops the scenario. `advise` records a warning instead; use it for legal but questionable states.
- `expect_error(message, fn, ...)` proves a guard rejected an operation before anything happened.

Entry points other than `run` name variants (`--entry high_contrast`). A variant
shares the scenario file so the claim and its exception live together.

## Running

```sh
uv run --isolated --no-project --script scripts/scenario.py --pid 123 --list
uv run --isolated --no-project --script scripts/scenario.py --pid 123 generic/actionable-controls
uv run --isolated --no-project --script scripts/scenario.py --pid 123 /tmp/check.py
```

Output is one JSON object: `ok`, `warnings`, `steps` with `name`, `ok`, `error`, `detail`.
Exit code `1` means a step failed. Names, text and `detail` can contain private data;
keep reports in OS temp space and quote only what a reader needs.

## Growing the suite

Add a scenario when the same check has been written twice by hand, or when a
defect class should never return. Generic scenarios state invariants any
accessible app should satisfy; app-specific scenarios state what one app promised.
Run the whole suite through the host project's task runner so every scenario
runs on the same fixture, and so a new file is picked up without registration.
