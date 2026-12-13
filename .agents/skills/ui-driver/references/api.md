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
- `tree` returns every match with `path`, `role`, `name`, `states`, `actions`, `readable`.
- `check` and `advise` return the condition, so they compose into a single expression.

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

## Errors that teach

An error names the operation, the selector, and what was there instead.
A reader should learn the UI's actual shape from the failure alone.

- Include the closest candidates: same role with another name, same name with another role,
  a matching node that lacked the requested action or state.
- Say why an action was refused: not advertised, rejected by the application, or the node
  vanished before dispatch.
- Keep private data out: names and text appear in `detail` for the caller, never in a
  shared log; native exceptions are summarized by type unless the driver raised them.
- Exit codes carry meaning: `0` pass, `1` a step failed, `2` usage error.

## Signatures first

A call should be usable from its signature and docstring alone: positional for the
required selector, keyword for filters, one return type per call. Defaults are the
common case (`wait` polls, `tree` does not). When a parameter needs a sentence to
explain, it is the wrong parameter.
