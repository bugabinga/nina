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
2. Read [issue memory](references/issues.md) and search before assigning work.
   Give each tester a different user goal from [journeys](references/journeys.md), not a sequence of keys or the suspected cause.
3. Start fresh PiPi sessions in parallel for independent roles, with explicit medium tier, no nested delegation and separate temporary workspaces.
   Give each the [live desktop guide](references/desktop.md), binary, time budget, goal, applicable issue history and read-only tracker scope.
   Workers follow the assignment only; do not recursively start a campaign.
   Include the [suggested reading](references/journeys.md#suggested-reading) in each brief and make clear that every tester may consult any relevant documentation at any time.
   Discovery starts without inspecting implementation code.
   If presets are unavailable, pass the role brief directly to ordinary children or run sequentially and disclose any lost independence.
4. Keep each editor alive across tasks, mistakes and retries.
   Require actual interaction, fresh accessibility observations, inspected screenshots and independent outcomes.
   Follow surprises before consulting implementation or logs.
5. Give a fresh `qa-adjudicator` the smallest credible reproduction including preceding state.
   Have it try to disprove the finding on the same build.
   Publish only confirmed, deduplicated evidence under the issue rules.
6. Verify teardown, remove disposable artifacts after review and retain no tester registry or journals.
   After a fix, retest the original sequence and the next operation, not a related symptom.

## Verdict

Report build, journeys actually completed, issue links, controls, unresolved observations and untested environments.
Distinguish failures from a blocked harness or an inconclusive comparison.
For release QA verify installed startup, a real edit/save/reopen, offline help and normal shutdown in addition to the journeys.
Name missing platform evidence explicitly.
Stop publication for missing required evidence, data loss, wrong input targets, hangs or unresolved release blockers and return the decision to the user.
A clean run covers only the paths observed.
