# Attribution

A failing check means the application, the driver, or both are wrong.
Deciding which is the job; iterating until it passes is not.
When the cause is not obvious, stop and attribute it before fixing anything.

## Order

1. **Consult the docs first.** Platform accessibility docs for the role, state, action or
   interface in question (AT-SPI, UIA, AppKit AX); the application's own contract for what it
   promises to expose. Many "bugs" are a wrong expectation about what a platform guarantees.
2. **Localize by layer.** The driver is adapter → session → scenario.
   A raw adapter call that fails is a driver or platform problem.
   A raw call that works but `session` mishandles is a driver problem.
   A scenario that asserts the wrong thing is a scenario problem.
   Only what survives all three layers reaches the application.
3. **Run the same check against a control app.** Any accessible application that is not the
   one under development and that the host already runs: a file manager, a text editor, a
   terminal. No app is known good by reputation; establish it for the check at hand.
   A control qualifies when the driver reads its tree, finds the same role, state and action
   the app visibly has, and the app's own client (its screen reader or inspector, if present)
   agrees. Then exercise the failing operation there. If the driver misbehaves on a qualified
   control too, the driver is at least partly guilty. If no control qualifies, say so and
   lean on layers 1, 2 and 4 instead of guessing.
4. **Then run a known-good driver path against the app.** The one-shot CLI, or a different
   platform client (a screen reader, an inspector tool) if one is available. If those also
   fail, the app is at least partly guilty.
5. **"Both" is common when both sides changed together.** Two wrongs can cancel into a pass,
   or stack into a failure neither explains alone. Fix one side at a time and re-run before
   concluding.

## Experiments

Temporary experiments are allowed on both sides to attribute a finding:
a debug print in the adapter, a probe in the application, a throwaway scenario in OS temp
space. They exist to answer one question and are deleted afterwards.
An experiment never becomes the fix by accident: the fix is the smallest change on the
side the evidence names, and the finding becomes a persisted scenario.

## Signals worth writing down

When attribution took longer than the fix, record what made it unclear:
a platform quirk, an assumption that turned out false, a layer that hid the other.
That note belongs in the scenario or the reference, not in a commit message nobody will read.
