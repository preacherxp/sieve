# 23 From 20 minutes to 5 on a real JVM build

## Decision

Can a developer get a reliable test verdict in five minutes on a change that
normally takes twenty? Measure from process start through exit, including
selection, compilation, startup and all required build tasks. A shorter first
verdict is distinct from completing a CI pipeline that also runs a full check.

## Acceptance criteria

- [x] Pin an independent Maven or Gradle project, revision, JDK, native test
      command, cache policy and machine. Screen for 10–30 minute full builds.
      A shorter pilot can test the procedure but cannot establish the target.
- [x] Freeze a consecutive history window before selection. Include at least
      three distinct production changes. Keep wide changes and full fallbacks
      in the results. Separate `NONE`, docs-only and test-only savings.
- [x] For each production change, run three warm full/selected pairs, alternating
      order on equivalent clean checkouts. Preserve test discovery, build flags,
      non-test tasks and failure propagation. Report raw times, medians, slowdowns
      and exclusions. Measure local records separately from CI selection.
- [ ] For a 20-minute claim, each change needs a full median of at least
      1,200 seconds, selected median at most 300 seconds, and at least two of
      three pairs meeting both the 5-minute and 4× targets. Report shorter
      workloads at their actual times.
- [ ] Revert at least one production fix with its regression tests retained.
      Compare fresh XML by module, suite, class, case name and failure/error,
      plus process status. Require nonempty full references, zero missed or
      extra failures and no unresolved build/report or cache discrepancies.
      A green-only window cannot establish failure retention.
- [ ] Profile the largest remaining cost and repeat the same pairs after the
      change. Keep required full-suite validation during rollout.

## First experiment

Use the existing [replay](../docs/reference.md#replaying-real-history) for
history, then repeat representative edits against the project's native command.
Keep logs and XML outside the checkout. Publish public projects and limitations
in [performance](../docs/performance.md); keep private results outside this repo.
Do not combine independent runs or add delays to manufacture a slow baseline.

### Frozen window: Apache Curator

Use the six first-parent commits ending at `0d09f025051f3a4def75bdeb472b0e7a20a0b12b`.
The production changes are `a19cc69` (watcher leak), `81bf992` (barrier)
and `0d09f02` (watcher compatibility). The other three are two test edits and
a Jackson upgrade. Reverse only `PersistentWatcher.java` at the tip for the
failure check. Follow the [JDK 17 unit job](https://github.com/apache/curator/blob/0d09f025051f3a4def75bdeb472b0e7a20a0b12b/.github/workflows/ci.yml#L52-L83),
including its initial install. The four separate ZooKeeper compatibility jobs
are outside this comparison.

The [experiment log](../docs/performance.md#apache-curator-unit-job) also checks
the barrier fix independently: `88dee99` adds `testSpuriousWakeup` immediately
after `81bf992`. Restore only the pre-fix production file at `88dee99`. This
exercises the newly narrowed selection without modifying the upstream test.

### Results and next step

All nine selected jobs finished within five minutes. Curator exceeded the
screening range: native jobs took 51–57 minutes. Eight used retries, so the
only usable pair is the watcher leak fix at 52:09 → 4:30. The
[raw times and exclusions](../docs/performance.md#isolated-production-runs)
do not establish repeatability. Both completed reversals reproduced every
terminal failure or error (three total) with no extras and matching exits,
but unrelated native retries prevented a clean regression pair. Keep full
validation. Screen a 10–30 minute job for stable, retry-free native runs
before starting another history window.
