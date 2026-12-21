# JVM feedback time: replay accuracy, Maven discovery and Gradle workers

15 December 2026 · Sieve 0.3.0, working tree based on `d3f8839`, including the
[JVM suite review](test-coverage.md#jvm-suite-review-2026-12-15). The original
experiments below used temporary wrappers and init scripts. See the
[implementation results](#implementation-results) for checks with the updated CLI.

**Result:** Replay now reproduces the five-case Spring selection, rejects an
empty full reference and gives no planted-bug credit for an existing failure.
Removing one Maven startup and one idle Gradle worker shortened feedback time
without changing which tests ran.

| Warm `sieve run` with release binaries | Full | Before | After | Median paired saving vs before |
| --- | ---: | ---: | ---: | ---: |
| Maven: Spring 6.1.16 → 6.1.17 | 3.694 s | 5.143 s | 4.124 s | 0.973 s |
| Gradle: one changed unit test | 1.489 s | 1.504 s | 1.254 s | 0.251 s |
| Gradle: same edit with 1,000 extra test classes | 2.634 s | 1.865 s | 1.617 s | 0.351 s |

These are medians of five runs per condition. The last column takes the median
of the five within-round differences. **Even after reuse, Maven selection was
0.430 s slower than full** on this small project. Test counts alone would have
predicted the opposite. See [release measurements](#release-measurements) for the raw samples.

## 1. Make replay reproduce the decision and earn its evidence

Three one-commit experiments used independent Git history in copies of
[`projects/maven`](../projects/maven), with actual Maven execution and XML reports.

| Control | Observed result | Acceptance test for a fix |
| --- | --- | --- |
| Commit only the root Spring bump. Compare `run --base HEAD^` with `replay --commits 1 --run`. | Direct: `changed = [pom.xml]`, `MODULES runtime`, 5 cases. Replay: `[impact.json, pom.xml]`, `ALL`, 17 cases. | The same POM-only revision selects `runtime` in both paths. A new undeclared module edge still selects `ALL`. |
| Commit only `README.md`. Run `replay --commits 1 --run -- -o -Dimpact.skip=true` to deliberately disable tests via the [fixture POM](../projects/maven/pom.xml#L8). | Zero full cases, zero selected cases. Exit 0, one usable pair, **98.3% savings** (2.662 s → 0.044 s). The build time was real; there was no test reference. | Mark a zero-case JVM reference unvalidated and exclude it from savings. Keep selected `NONE` with a nonempty reference eligible. |
| In [`AsyncWorker`](../projects/maven/runtime/src/main/java/example/AsyncWorker.java), return `"late"` instead of `"done"` and add an unused private method returning `true`. Run `replay --commits 1 --run --plant -- -o`. | [`AsyncIT`](../projects/maven/runtime/src/test/java/example/AsyncIT.java) alone failed in all four runs. Flipping the unused boolean got credit for one detected and reproduced bug. | Count the original failure as real evidence. Only credit planted failures against a conclusive, passing, nonempty unmutated reference; check failed classes as well as exit status. |

[Replay preparation](https://github.com/preacherxp/sieve/blob/d3f8839/src/replay.rs#L43) regenerated `build_fingerprint`
separately for parent and commit. That synthetic diff prevented
[POM narrowing](../src/main.rs#L414). The fix applies one parent-derived
configuration to both snapshots. Real build edits still trigger the stale-graph
check, and normal runs still treat configuration edits as build inputs.

As a diagnostic only, ignoring `impact.json` in the temporary replay config
restored the five-case decision. Two logging wrappers exposed a second issue:
the [preliminary select](https://github.com/preacherxp/sieve/blob/d3f8839/src/replay.rs#L443) launched default `mvn` twice
without the requested `--executable` or `-Dprobe=timed` (1.037 + 1.096 s).
The timed selection then read both models again through the requested executable
with the flag. Both wrappers forced offline operation.

The [inconclusive check](../src/timing.rs#L38) and [usable-pair filter](../src/replay.rs#L177)
previously accepted a successful empty reference. [Planting](../src/catalog.rs#L423)
credited any failing mutated reference, even if the original already failed.
These controls exercised static replay.

## 2. Read the current Maven model once per invocation

The [POM comparison](../src/pomdiff.rs#L28) reads current and merge-base models.
With a stale fingerprint and a `MODULES` decision, the [graph check](../src/main.rs#L1610)
read the current model again. The trace for the Spring bump was **current →
base → current → verify**. The redundant read alone took a median 0.869 s.

The trial wrapper replayed the first current XML only within one invocation,
after matching arguments except `-Doutput`. Control runs compared both current
outputs ignoring the generator comment. The CLI now keeps the
[parsed current models](../src/setup.rs#L498) for [graph construction](../src/setup.rs#L639)
and [stale checks](../src/setup.rs#L826), including shared tests. A module that
cannot be matched to the reactor output still gets its own lookup.

- Both selections ran the same five `runtime` integration classes. Changing
  `greeting=hello` to `greeting=changed` alongside the bump failed only
  [`ResourceIT`](../projects/maven/runtime/src/test/java/example/ResourceIT.java)
  in current, trial and full runs. All returned 1.
- Adding `runtime → pricing` without refreshing the graph produced `ALL` and
  17 cases in both current and trial runs, with the new dependency named.

## 3. Keep Gradle tasks, drop excluded class files

In [the two-suite sample](../samples/gradle-test-suites/build.gradle#L15),
change `Integer.sum(2, 2)` to `Integer.sum(1, 3)` in `IndependentTest`. The
[original adapter](https://github.com/preacherxp/sieve/blob/d3f8839/src/gradle.init.gradle#L51)
saw a nonempty global selection and started **two** test JVMs for one unit case.
We compared two approaches:

1. **Reject task skipping.** An `onlyIf` check skipped a task whose nonempty
   candidate inventory consisted entirely of explicitly excluded top-level
   classes. It saved 0.258 s per pair at the median. But a deliberately failing
   `doLast` check for missing integration artifacts never ran: exit **0**
   instead of **1**, with identical passing test XML. This was a defect in the
   prototype, not an observed failure of the current subset path.
2. **Filter files as well as test names.** In `doFirst`, only for the
   [exclude list](../src/main.rs#L1239), add `test.exclude(cls.replace('.', '/') + '.class')`
   for each excluded class. Keep the existing name filters. The task ran its
   artifact check, propagated failure and started just one worker.

Both probes matched the current selected classes, case counts, failures, errors,
skips and exit status on the following edits. Full runs executed four cases;
all three variants returned 1 and reported the same failing classes per edit.

| Edit | Failing classes | Selected cases | Workers before → file filter |
| --- | --- | ---: | ---: |
| Wrong expected sum | `IndependentTest` | 1 | 2 → 1 |
| Shared test fixture returns the wrong name | `DeliveryIT` | 1 | 2 → 1 |
| Production slug uses lowercase | `LabelTest`, `DeliveryIT` | 3 | 2 → 2 |
| Wrong integration resource | `DeliveryIT` | 4 (`MODULES`) | 2 → 2 |

For the fixture failure, `--observe` still ran four cases on two workers and
reported zero misses.

## Prototype measurements

macOS arm64, JDK 22.0.2, Maven 3.9.16, Gradle 9.6.1. Release build, isolated
Git copies with committed green source versions, warm dependencies, sequential
timed builds. Measured process start to exit for `sieve run --workspace PATH
--base HEAD --output OUT` or `--full` instead of `--base HEAD`. Output and
logs lived outside the copies. Maven used `-- -o` with a logging executable;
Gradle used `-- --offline --no-build-cache --continue --info --init-script PROBE`.
The same instrumentation ran with optimization off for controls. Counted
`Starting process 'Gradle Test Executor` lines and checked `fixtures reports`
after timing. No reported dependency/image fetches or Gradle `FROM-CACHE` hits.

After discarding one warmup round, we alternated full/trial/current and
current/trial/full for five rounds. Seconds in round order:

| Experiment | Current | Trial | Full |
| --- | --- | --- | --- |
| Maven reuse | 4.835, 4.965, 4.531, 4.720, 4.752 | 3.785, 3.765, 3.741, 3.745, 3.827 | 3.579, 3.482, 3.541, 3.476, 3.515 |
| Gradle file filter | 1.349, 1.480, 1.358, 1.406, 1.360 | 1.098, 1.130, 1.120, 1.142, 1.117 | 1.376, 1.434, 1.387, 1.556, 1.421 |
| Gradle task skip (rejected) | 1.650, 1.494, 1.467, 1.403, 1.427 | 1.182, 1.222, 1.243, 1.145, 1.252 | 1.436, 1.613, 1.491, 1.430, 1.441 |

These are local fixture results, not estimates of hosted CI time. For a pilot,
sample real PRs by change type and compare the project's actual native command
against selected runs. Report median and p95 feedback time, full fallbacks by
reason, and missed and selected-only failures separately. Alternate order:
[static replay](../src/replay.rs#L490) runs full first, while [walk](../src/replay.rs#L745)
runs selected first and [reuses output](../src/catalog.rs#L753). The
[artifact probe](../src/coldstart.rs#L71) cannot rule out daemon or task-cache
effects. Their magnitude was not measured here.

## Implementation results

16 December 2026 · Local release binaries, before and after the fixes.

- [Replay](../src/replay.rs) now reuses the parent fingerprint, passes model
  arguments to preview and reads the measured run's selection directly. The
  Spring bump selected 5 of 17 cases. A zero-case reference returned 1 and
  produced no usable timing pair. A docs-only commit with 17 full cases and
  zero selected cases still counted as a usable pair. The existing `AsyncIT`
  failure stayed visible with **zero** planted detections. A historical checkout
  missing a configured module returned 1 with no selection, even with a previous
  preview at the same output path. [Regression tests](../tests/replay.rs).
- [Maven](../src/setup.rs) reused the parsed current models. Adding a dependency
  edge, introducing a shared test artifact and failing model discovery each
  still produced `ALL`. No models are reused across executions.
- [Gradle](../src/gradle.init.gradle#L63) matches exact relative class file
  paths against a set, avoiding wildcard interpretation. With one unit test
  selected, the integration task's audit ran without a second worker. The
  deliberate audit failure returned 1 on Gradle 8.13 and 9.6.1.
  The [sample harness](../tests/support/sample_projects.rs#L347)
  checks the worker count and audit inside an existing mutation run.

The class-level fixture verifier passed the baseline and all 21 scenarios on
each tool. Native checks passed for [POM changes](../tests/native.rs#L946),
[native includes and observation](../tests/gradle_conventions.rs#L290),
[configuration cache](../tests/native.rs#L1252), [receipts](../tests/receipt.rs),
[task artifacts](../tests/native_tasks.rs#L144), sample mutations, static replay
and [local history walks](../tests/records.rs#L1103).

### Release measurements

We saved a release binary after the JVM suite review and before the three
fixes. We repeated the prototype protocol with the old and new binaries and
the new binary's `--full`, removing the Maven logging executable and Gradle
probe. Both selections ran the same tests. The dependency edit started
`help:effective-pom` twice instead of three times. The unit edit started one
test worker instead of two. One Gradle pair was slower despite the saved worker.

| Seconds in round order | Before | After | Full |
| --- | --- | --- | --- |
| Maven | 4.916, 4.902, 5.224, 5.150, 5.143 | 3.933, 3.929, 4.124, 4.225, 4.333 | 3.656, 3.694, 3.535, 4.039, 3.710 |
| Gradle | 1.504, 1.460, 1.570, 1.614, 1.409 | 1.743, 1.254, 1.194, 1.316, 1.158 | 1.491, 1.480, 1.510, 1.489, 1.479 |
| Gradle with 1,000 extra classes | 1.876, 1.865, 1.852, 1.815, 2.072 | 1.648, 1.461, 1.617, 1.464, 1.650 | 2.634, 2.445, 2.773, 2.411, 2.638 |

The `ResourceIT` failure and all four Gradle failure edits above again returned
1 with identical failing classes in both binaries and full execution. The
two-suite failures kept both workers. Observation ran all four cases with zero
misses. The new Maven dependency edge selected `ALL` and ran 17 cases.

For the larger Gradle check, we added 500 unrelated one-method JUnit classes to
each `app` suite in a temporary copy. An init script added an integration audit
action to all three conditions. Full execution ran 1,004 cases. Both selections
ran one case and the audit. The updated binary started one worker instead of two
and finished faster in all five pairs. Replacing the edited test with a failing
`@Nested` test and a failing `@TestFactory` dynamic test produced both failures
and exit 1 in both selections and the 1,005-case full run.

### Public project checks

Both experiments changed a test dependency in an isolated checkout after
committing the output of `sieve init`. The edits were synthetic, not upstream
failure cases. We ran full builds and checked the selected XML against the
relevant part of each full suite. Separate offline runs of the two release
binaries had identical selected classes, counts, skips and failures. Those
builds overlapped other checks, so they are excluded from timing comparisons.

We timed **selection only** separately: `sieve select --workspace PATH --base HEAD
--output OUT -- -q -o`, sequentially with one warmup pair and five alternating
pairs. Every measured pair selected the same modules with three model lookups
before and two after. These times exclude compilation and test execution.

| Project | Median before | Median after | Median paired saving | Paired savings in order (s) |
| --- | ---: | ---: | ---: | --- |
| Apache Commons Text | 2.609 s | 1.763 s | 0.816 s | 0.780, 0.860, 0.844, 0.806, 0.816 |
| Google Gson | 3.317 s | 2.197 s | 1.160 s | 1.231, 1.160, 1.203, 1.035, 1.041 |

- [Apache Commons Text `e11ec46`](https://github.com/apache/commons-text/tree/e11ec46d5cd8731e5f02568cdbaf752503a47204):
  Commons CSV 1.14.1 → 1.14.0, JDK 17.0.21.1, `--task clean --task test`.
  This single module ran all 103 classes and 2,042 cases in both full and
  selected execution. Its Mockito profile excludes JDK 22, so the checks used
  JDK 17.
- [Google Gson `e44a74a`](https://github.com/google/gson/tree/e44a74aa314719656369f5f6773fe0d358f8a8cd):
  override Truth 1.4.5 with 1.4.4 in `extras`, JDK 22.0.2, default `clean verify`.
  Selection ran the five `extras` classes and 41 cases. An independent XML count
  confirmed the same `extras` inventory among 5,003 executed cases, 22 skipped
  and no failures or errors in full execution. The full XML repeats 305
  `(module, suite, classname, name)` identities, including Guava `MapClearTester`
  tests. Sieve's [strict parser](../src/reports.rs#L86) rejects those duplicates.
  Do not count this as a validated replay pair. The `test` goal alone failed
  to compile Gson's JPMS tests; the comparison used `verify`.
