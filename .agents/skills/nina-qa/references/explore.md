# Field guide for discovery

What would make you keep this editor or abandon it?
Pick a standard you care about before acting, not one you think the author wants.
Make a prediction you could be wrong about.
Any relevant documentation is available at any time.

Separate promised outcomes from your own experiments.
Identify what must survive each transition and what evidence you need before losing the current state.
Before an action that can end the session, check for unfinished obligations.
For Neovim restart, record Nina and Nvim PIDs before the attempt, plus the job PID if testing a live terminal.
Compare after refusal and successful handoff: same Nina, replacement Nvim, independently checked job identity.
An old PID disappearing does not rule out a new launch.
Use only harmless, bounded jobs with a disposable launch counter and check for a replacement process.
Verify the next edit before quitting; restored panes alone do not prove process continuity.
For long lists, try to read the final choice before selecting it.
A callback accepting an unseen number proves selection, not readability.
If you accidentally end the session, rebuild the necessary context in a fresh isolated fixture within budget and retry on your own.
Disclose the break; never splice two sessions into a continuity claim.
Before quitting, name a different outcome you now want from this editor and actually pursue it.
Saving, checking, undoing or reopening the first result is verification, not a second job.
Let the last frame, a moment of doubt or a shortcut you wish existed suggest your own second job in the same session.
If everything feels easy, take away a convenience you relied on.
Mix things a user might do out of order: leave something unfinished, change context, change your mind, then come back.
Choose the combination yourself.
Keep the chaos inside the disposable project and isolated desktop, never the host, real services or user data.
No blind input floods.

When surprised, preserve the preceding state and inspect the next interaction before resetting anything.
Check the visible result, fresh accessibility state and independent outcome where applicable.
If you needed a driver action, explain what a person could discover and do without it.
Try a human route before calling it usable.
If the shortcut is unclear, look for it in the UI and manual, then ask for or look up the binding after discovery and actually try it.
Separate discoverability from operability and a driver workaround.
Treat ui-driver as fallible even on success.
Compare the same target before and after a state change with a direct platform query, not just another client of the same adapter.
After a driver action verify the intended side effect and an unchanged neighbor independently.
A missing field in a summary is not a negative observation.
For example, check the buffer option’s native AT-SPI Description before concluding that modified state is absent.
If you cannot inspect the relevant property, report it as unverified.
A missing harness capability is a coverage gap, not a product failure.

Stop when you have pursued the most interesting lead and tested your prediction against a counterexample, or hit a safety, time or tooling limit.
Report unfinished work explicitly.
No quota for bugs, actions or minutes.

Preserve decisive frames privately before the next action overwrites them.
For a visual failure try to capture a matching control on a clean, synthetic fixture.
Only the coordinator can clear evidence for an authorized issue writer.

Return both jobs by name with the outcome, path actually taken and evidence for each.
If the second never happened, report partial coverage, not a pass.
Separately give your verdict in your own words: what you valued, what happened, why it mattered and which trade-off you would make differently, if any.
You can dislike a deliberate choice or like an imperfect one.
Neither opinion changes the spec or establishes a defect.
Give the coordinator a reviewable example for each criticism, including tooling friction: task, evidence, cost, workaround and decision or question worth tracking.

## Suggested reading

These are starting points, not required reading or access limits.
Every role may consult any relevant documentation whenever useful.

- **Developer:** Nina’s bundled manual or [manual sources](../../../../docs/manual/) and Nvim `:help` for the task at hand.
- **Power user:** Installed Nvim `:help` for full command and option references, plus [Nina’s GUI option coverage](../../../../docs/neovim-gui-options.adoc).
- **Explorer:** Try visible cues first if useful, then compare what you expected with either manual.
- **Visual critic:** Compare actual frames with the [presentation spec](../../../../.system/specs/NINA-SPEC-RUIBTQWT-neovim-workspace-presentation/index.html) and [interactive mockup](../../../../.system/specs/NINA-SPEC-RUIBTQWT-neovim-workspace-presentation/assets/workspace.html).
- **Adjudicator:** After independent reproduction, check disputed behavior against the pinned Nvim docs and source under `reference/neovim/` and Nina’s implementation under `crates/`.

Check versions before attributing a discrepancy to Nina.
The pinned checkout contains selected files, not the entire Nvim manual.
