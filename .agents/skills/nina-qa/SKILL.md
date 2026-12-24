---
name: nina-qa
description: Use for exploratory Nina QA, “qa nina”, “qa <area>”, “test Nina like a human”, “hunt for bugs”, “qa release” or release readiness. Not routine checks, individual bug investigations, fixes, pushes or landing.
---

# Nina QA

Find failures that emerge while doing real work.
A green suite is not a campaign.

## Route

- `/skill:nina-qa` without arguments, `qa nina`, human testing or bug hunt → full campaign.
- `/skill:nina-qa scrolling`, `qa scrolling` or another area → one relevant journey plus a second perspective around that boundary.
- `/skill:nina-qa release`, `qa release` or pre-publication → full campaign on the verified candidate package, not the checkout or an installed older version.
- QA never authorizes fixing, merging, publishing, changing personal configuration or waiving a release gate.

## Coordinate

1. Pin source revision, build identity, OS, Nvim version and configuration.
   Run the project gates and identify the binary before sharing it with testers.
   If a candidate cannot be verified, report that gap rather than substituting a build.
   Before assigning Linux sessions, run the [private input preflight](references/desktop.md#start) on that binary.
   Stop on failure and pass the verified compositor options to every tester.
2. Search [issue memory](references/issues.md) privately and choose distinct [assignments](references/journeys.md).
   Reserve time for follow-up and independent challenges.
   Keep prior reports, expected failures and other testers’ conclusions out of discovery briefs.
3. Start fresh medium-tier PiPi sessions in parallel with separate temporary workspaces and no nested delegation or recursive campaigns.
   Send each the [live desktop guide](references/desktop.md), [field guide](references/explore.md), binary, time budget, goal and read-only tracker scope.
   Any relevant documentation is fair game at any time; discovery starts without inspecting implementation code.
   If presets are unavailable, pass the role brief to ordinary children or run sequentially and disclose lost independence.
4. Require the tester’s own quality standard and a self-directed second journey in the same editor, not just completion of the assignment.
   Ask for both job names, evidence for each and a personal verdict in the brief.
   Review actual frames, accessibility observations and outcomes.
   A recheck of the first job is not a second job; send incomplete work back if feasible or report partial coverage.
   Treat ui-driver as a second product under test.
   Assign a fresh tester to cross-check a consequential driver observation and action against an independent native client and actual outcome, including a control where the state changes.
   Use the [attribution guide](../ui-driver/references/attribution.md) with isolated, authorized processes only.
   Follow surprises before diagnosis.
   For visual work compare the tester’s observations with the presentation spec and mockup; distinguish design intent from personal judgment.
5. After independent reports, share relevant issue history and controls for targeted regression work.
   Check the original path, preceding state and next operation against evidence, not the tester’s verdict.
   Fill coverage gaps or name them.
6. Have a fresh `qa-adjudicator` challenge credible defects and a consequential apparent success even if nobody reports a bug.
   Give the goal, preceding state and evidence without the proposed cause or verdict.
   Require independent reproduction on the same build and a control that could contradict the claim.
   Reconcile each concrete criticism and driver limitation against GitHub, not just confirmed bugs.
   Verify the observation independently; track usability proposals and open investigations without claiming a defect or changing the spec.
   Review the draft and public-safe screenshots with the [attachment guide](references/issues.md#attach-the-evidence) before assigning a writer.
   Include the guide in the writer’s brief.
7. Verify teardown and remove disposable artifacts after review.
   Keep no tester registry or journals.

## Learn from interventions

Whenever you have to correct a tester, identify the missed judgment, not just the missing result.
Teach it at the narrowest reusable level: role habit, shared field guide or tool instructions.
Check existing guidance first; if it failed, improve the decision point or evidence check rather than repeating the rule.
Try a different case with a fresh tester without prompting the answer.
Report what transferred and what still needed help.
Do not change specs, expand permissions or keep tester dossiers.

## Verdict

Report build, journeys actually completed, issue links, controls, unresolved observations and untested environments.
Report Nina and ui-driver findings separately, distinguishing confirmed defects, unsupported observations, untested paths and inconclusive or blocked comparisons.
Give outside perspectives their own space, including disagreements and friction in spec-compliant behavior.
For each actionable finding link its issue or explain what prevented tracking.
The spec remains authoritative; preferences alone never become bugs, release blockers or requirements.
For release QA verify installed startup, a real edit/save/reopen, offline help and normal shutdown in addition to the journeys.
For Linux offline help, use the [isolated manual probe](references/offline-manual.md) on the verified extracted installation; a private compositor alone does not isolate a browser.
Name missing platform evidence explicitly.
Stop publication for missing required evidence, data loss, wrong input targets, hangs or unresolved release blockers and return the decision to the user.
A clean run covers only the paths observed.
