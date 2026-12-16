# API principles

The driver is used by an agent that pays for every round trip with time and context.
Three properties make it efficient; every change to `drive.py`, `session.py` or
`scenario.py` is judged against them.

## Free state updates

Every call returns the state it observed, even when its main job was an action or an
assertion. The caller's next decision usually needs what is on screen now; returning it
saves a separate observation.

- `act` returns the node as seen before dispatch, with its `path`.
- `wait`, `absent` and `resolve` return the matched node, or the snapshot that proved absence.
- `tree` returns every match with `path`, `role`, `name`, `description`, `states`, `selection_container`, `actions`, `readable`.
- `description` is the native AT-SPI Accessible description, not a state or selector.
  `""` means the provider returned an empty string; `null` means unavailable (including on other platforms).
  On Linux it is fetched with Name in the same properties request, not read again before dispatch.
- `selection_container` reports whether the node advertises AT-SPI Selection (`null` on other platforms).
  It is not an action or a promise that a native selection request would succeed.
  Inspect `selected` in item `states` for the observed selection, and each item's `actions` separately.
  The driver does not issue Selection requests.
- `text` and `styles` return the value and record the node they read it from in the step.
- `check` and `advise` return the condition, so they compose into a single expression.
- A run that breaks outside the scenario API still reports every step it finished.

Return `None` only when nothing was observed; never when something was.

## Batching

One process should be able to run a whole flow. Prefer, in order:

1. **One call, one snapshot, many answers.** A snapshot may be reused for several selectors
   when the UI cannot have changed between them (`select` on a returned tree).
2. **One call, many steps.** A scenario runs a list of steps in one session; it is the
   unit of batching, not the CLI command.
3. **One call, one action.** An action is never batched with the observation that must
   confirm it; the confirmation needs a fresh snapshot by design.

Batching never means acting on stale state. Steps that act always observe first.

### Acting on the right node

A walk takes thousands of round trips, and paths are child indices. Two rules keep an
action on the node that was chosen:

- **Scope by identity, not by position.** `act(..., within=container)` resolves the
  container (`role`, `name`) and the control in the snapshot it dispatches on. A row that
  moved between observations cannot redirect the action to another row's identically named
  control. A container given only by `path` still scopes by position and cannot be checked.
- **Read the node again right before dispatch.** `session.act` refreshes role, name and the
  action list on the same native handle. A node that was relabelled, replaced or removed
  since it was observed stops the action with `node changed before dispatch` or
  `node vanished before dispatch`; the action index is the one read at dispatch time.
  Every adapter supplies `refresh`; a node without one is acted on as observed.

## Errors that teach

An error names the operation, the selector, and what was there instead.
A reader should learn the UI's actual shape from the failure alone.

- Include the closest candidates: same role with another name, same name with another role,
  a matching node that lacked the requested action or state.
- Say why an action was refused: not advertised, rejected by the application, or the node
  changed or vanished before dispatch.
- Keep private data out: names, descriptions and text appear in results for the caller, never in a
  shared log; native exceptions are summarized by type unless the driver raised them.
- Exit codes carry meaning: `0` pass, `1` a step failed, `2` usage error.

## Signatures first

A call should be usable from its signature and docstring alone: positional for the
required selector, keyword for filters, one return type per call. Defaults are the
common case (`wait` polls, `tree` does not). When a parameter needs a sentence to
explain, it is the wrong parameter.
