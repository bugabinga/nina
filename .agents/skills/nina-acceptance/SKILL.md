---
name: nina-acceptance
description: Use for Nina spec acceptance, substantial feature completion, performance-sensitive changes and release QA planning. Not for routine loop retries.
---

# Nina acceptance

- Separate implementation, independent review and publication.
  A green loop establishes none of the latter two.
- At a feature milestone select affected specs and journeys.
  For full acceptance include all current specs, even those marked done.
  Resolve scope from the requested revision of `.system/specs/`, its bundled references and applicable plans, not a historical ID list.
  Record the scope revision, candidate SHA, relevant environment and intended exclusions before review.
  Treat changes since an earlier review explicitly: added, changed, removed, unaffected.
  Reuse evidence only after checking that its requirements and tested behavior still apply.
- Translate each requirement into an observable expectation, including failure paths.
  Compare against actual results, not just test names or the implementation's own verdict.
  For native UI use isolated Weston, native accessibility observations and rendered frames separately.
  Arrange fresh blind exploratory QA after substantial features.
- For independent acceptance obtain separate fresh non-implementer judgments from Claude and OpenAI on the same candidate and scope, without sharing verdicts first.
  Require cited observations for completeness, fidelity, usability, visual quality, robustness, maintainability and performance where applicable.
  Explain exclusions, preserve dissent and report unavailable reviewers as missing coverage.
  Review integration separately for a full campaign.
- On performance-sensitive changes identify which measurements need refreshing.
  At release QA planning revisit both performance reports and workspace evidence for the candidate.
  Use `mise run campaign core` for Divan, `mise run campaign presentation` for native latency on a quiet Linux host, `mise run campaign workspace` for native journeys and frames.
  Run separately on demand, never inside a retry gate or concurrently with builds.
  The benchmark reference is pinned independently of spec scope; check workload comparability before interpreting results.
  Synthetic tests are not measurements.
- Keep local reports under `.pi/loop/campaigns/<candidate>/`, alongside the task outputs.
  Cite requirements, evidence, reviewer identities, observations, disagreements and untested cases.
  Distinguish confirmed defects from inconclusive measurements and missing evidence.
  Feed reproducible defects back into implementation with a regression case where practical.
  Never infer acceptance from missing evidence or turn a missing review into an implementation retry.
- Do not use the historical `verify:specs` release ledger as a live spec inventory.
  Package QA and actual publication evidence belong to the separate release procedure.
  No campaign authorizes publishing.
