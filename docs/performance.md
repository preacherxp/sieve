# Preliminary performance measurements for this repository

## Apache Curator unit job

The [20-minute to 5-minute milestone](../issues/23-slow-jvm-feedback.md) is open.
The benchmark uses the [upstream unit job](https://github.com/apache/curator/blob/0d09f025051f3a4def75bdeb472b0e7a20a0b12b/.github/workflows/ci.yml#L52-L83)
on macOS ARM64 (M4 Pro, 48 GiB), Temurin 17 and Curator's Maven 3.9.4 wrapper. It includes
`clean install -DskipTests` followed by `verify` on the same nine-project
reactor as the unit job. Only `verify` uses Sieve (`--task verify` with
`class_level` and experimental `explicit_construction` enabled). The four separate ZooKeeper compatibility jobs are
not timed. Both commands run offline with warm dependencies.

The six-commit preview ending at `0d09f02` produced six `MODULES` decisions:
nine modules for each of the three fixes and two test changes, twelve for the
Jackson upgrade. These are graph decisions before compilation. Two issues
surfaced during execution:

- Develocity 1.22.2 wrapped the test plugin in a proxy. The extension could
  not set `skipTests` and upstream tests ran. Disabling only the local build
  cache did not fix that. The comparison uses `-Ddevelocity.enabled=false`
  on **both** sides. Surefire 3.0.0-M5 also needed its older exclusion-list
  accessor to preserve native discovery.
- A change to `DistributedDoubleBarrier` reached a test that shared a base
  with other tests. Sieve treated `super.teardown()` in a sibling as a
  possible call to the changed test. Distinguishing direct calls from
  virtual calls reduced the recipes proposal from 59 classes to one.
  The watcher probe still reached 59 through listener implementations with
  default class-level dispatch.

At `0d09f02`, the upstream `verify` warm-up alone took **52:35.82** on this
machine, longer than the 10–30 minute screening range. Of 720 cases, six
were skipped. `TestSimpleDistributedQueue.testOffer1` passed only on retry
after a connection loss, and Develocity restored 17 goals. This run is
excluded from matched comparisons. Recipes took 35:30 and Framework 12:48.
The default watcher proposal included all 53 recipes classes with reports.

The watcher reaches internal cache and listener implementations. Their
interface callers pulled unrelated locks, elections and queues into the run.
With [explicit construction](reference.md#class-level-selection), the same
compiled recipes probe proposed 13 classes, including the watcher, cache
and TTL node tests. The probe counts proposals, not elapsed time. The
experiment assumes explicit Java construction: recipes uses direct factories
and anonymous callbacks, its test resources contain logging configuration,
and the discovery server's reflective payload construction uses a no-argument
constructor, which stays on the wider path.

Two initial barrier runs overlapped other builds and used class-level
selection without `explicit_construction`. Neither qualifies:

- At `81bf992` the selected job took 28.45 seconds: 15.22 for install and
  13.23 for verify. The XML contained all three `TestDistributedDoubleBarrier`
  cases and no other cases. Native `verify` took 53:01, but
  `TestFramework.testExistsCreatingParents` and `TestLeaderSelectorEdges.flappingTest`
  passed only on retry.
- At `88dee99`, restoring only the pre-fix barrier produced four selected
  cases in 55.46 seconds. Both builds failed `testSpuriousWakeup` on the
  initial attempt and both retries. The full run also retried `flappingTest`.
  The original report reader stopped at that XML, leaving the full archive
  incomplete. This is evidence for the specific failure, not a validated pair.

With `explicit_construction` on, reversing only the watcher at `0d09f02`
ran 35 selected cases in 160.83 seconds (15.72 install, 145.11 verify).
Both builds reported `ClassCastException` in `testDelegatingClientWatching`
and `testDelegatingClientCuratorListenersNotLeaking` on all three attempts.
Native `verify` stopped at recipes after 48:36 and two other tests passed
only on retry: `TestLeaderSelectorEdges.flappingTest` and
`TestInterProcessReadWriteLock.testBasic`. The original reader again stopped
before archiving all XML. This check is excluded too.

On the first isolated watcher reversal, the selection reproduced the two
expected errors in 150.85 seconds. The native fork terminated during
`TestReconfiguration` (exit 2) before the recipes module ran. Both commands
returned 1 but the full XML contained neither watcher error, so the script
rejected the comparison.

On a fresh run after that crash, both builds exited 1 with exactly the two
expected watcher errors (587 native cases in 2896.66 seconds, 35 selected
in 150.56 seconds). `TestLeaderSelectorEdges.flappingTest` passed only on
retry in the native run. The two terminal errors matched, but the pair was
excluded.

The isolated barrier reversal produced the same single terminal failure in
both XML inventories: `TestDistributedDoubleBarrier.testSpuriousWakeup`.
Both commands exited 1 (585 native cases in 2989.45 seconds, four selected
in 50.13 seconds). Native `TestLeaderLatch.testWithCircuitBreaker` and
`TestLeaderSelectorEdges.flappingTest` passed only on retry, so this is not
a clean regression pair. Across the two completed reversals, selection
retained all three terminal failures/errors with no extras. That comparison
does not cover the transient failures seen only in the native runs.

### Isolated production runs

**One of nine pairs was usable.** For the watcher leak fix, the second
pair took 52:09.23 native and 4:30.50 selected (11.57×, saving 47:38.73).
All nine selected jobs finished below five minutes, but eight native jobs
had tests that passed only on retry. `TestLeaderSelectorEdges.flappingTest`
alone retried in six. No fix had three usable pairs, so this does not
establish repeatability. Both sides exited 0 with stable final inventories.
The selected runs had no retries or adapter fallbacks. Times below include
install and verify, in seconds. The release binary SHA-256 was
`fb1da2eb0bf67a0eaf5fe554d48c6e82c269fb4f47686b515c8bda1da1123f5d`.

| Fix | Pair, first command | Native | Selected | Executed cases | Exclusion (native retry) |
| --- | --- | ---: | ---: | --- | --- |
| Watcher `0d09f02` | 1, selected | 3151.25 | 273.81 | 714 → 101 | `TestLeaderSelectorEdges.flappingTest` |
| | 2, native | 3123.18 | 273.67 | 714 → 101 | `TestLeaderSelectorEdges.flappingTest` |
| | 3, selected | 3388.46 | 272.56 | 714 → 101 | `TestSetData.testIdempotentSetConnectionLoss`, `TestLeaderLatch.testWithCircuitBreaker` |
| Barrier `81bf992` | 1, selected | 3180.25 | 24.15 | 711 → 3 | `TestCreateReturningStat.testIdempotentCreateReturningStat`, `TestLeaderSelectorEdges.flappingTest` |
| | 2, native | 3150.55 | 20.82 | 711 → 3 | `TestLeaderSelectorEdges.flappingTest` |
| | 3, selected | 3159.44 | 20.35 | 711 → 3 | `TestPathChildrenCache.testChildrenInitializedNormal` |
| Leak `a19cc69` | 1, selected | 3101.92 | 268.90 | 711 → 99 | `TestLeaderSelectorEdges.flappingTest` |
| | 2, native | 3129.23 | 270.50 | 711 → 99 | None |
| | 3, selected | 3126.70 | 268.77 | 711 → 99 | `TestLeaderSelectorEdges.flappingTest` |

Raw medians including excluded runs (native / selected): watcher
3151.25 / 273.67, barrier 3159.44 / 20.82, leak 3126.70 / 268.90 seconds.
Only the second leak pair contributes to validated timing; it had no slowdown.

The watcher runs spent 9.88–10.90 seconds on the clean install. From the
selected XML, recipes accounted for 131–133 seconds (35 cases), service
discovery 63 (26), async 50 (34) and the discovery server 1–2 (6).
`TestServiceDiscovery` was the largest single suite at 49–50 seconds.
XML times describe where execution went; the table uses process wall time.
The selected barrier runs spent 9.70–11.10 seconds on install and 10.65–13.05
on verify. All three executed `testBasic`, `testMultiClient` and `testOverSubscribed`.
Short Rust checks overlapped the first native barrier run. The JVM jobs ran serially.

### Reproduction

Run [the benchmark](../scripts/benchmark-curator.py) with `JAVA_HOME` set
to JDK 17 and a warm Maven repository. Each invocation needs a fresh output
directory. The script clones the local checkout twice, logs the commands,
and saves selection JSON, native XML, exit codes and both elapsed times.
`summary.json` reports both medians, slowdowns and whether the timing goal
was met for that fix. Check `fallbacks` in each selected `result.json` for
plugin errors that widened execution.
Run the cases sequentially for isolated timings:

```bash
cargo build --locked --release
git clone https://github.com/apache/curator.git validation-results/curator
status=0
for change in watcher barrier leak regression barrier-regression; do
  python3 scripts/benchmark-curator.py validation-results/curator "$change" \
    "validation-results/curator-$change" || status=1
done
test "$status" -eq 0
```

Each fix gets three alternating pairs. Each reversed fix gets one correctness
pair; a red job can stop at the failing module. The script rejects duplicate
identities, unstable inventories, unexpected failures, mismatched exits and
missing selected failures. On retries, M5 can put the last attempt's totals
above the original cases. The benchmark requires the original console totals
to match those cases and both retries to reproduce a terminal failure or error.
It archives all XML before checking totals, records cases that passed only on
retry under `flaky`, excludes their entire pair and exits nonzero. All three
pairs must be usable to meet the timing goal.

Other screening runs: Apache Commons Pool `c326e5e` passed 373 cases with
13 skipped in a 6:45 Maven `clean test` warm-up. Resilience4j `2671d78`
failed `LockFreeSlidingTimeWindowMetricsTest.stressTest` during the native
Gradle build. Neither supplies a qualifying timing pair.

## Repository fixture environment

Measured 2026-09-21 on macOS ARM64, Java 17.0.20.1, Maven 4.0.0-rc-6 and
Gradle 8.13. The source checkout is based on
`72690f0c0529fdc7579a8168a79c6d93629fa542` plus this implementation's working-tree
changes. Each comparison starts from the same copied fixture and applies the named
mutation from `scenarios.json`; its Git base is the isolated baseline commit. Raw samples, build versions, source
status, selections, execution inventories, and failures are in
[performance-results.json](performance-results.json).

## Local build timing

Seconds: **median (minimum–maximum)**. Each condition has one warmup and five
measured runs. Order alternates between native/full/selected and selected/full/native.
These are preliminary developer-machine measurements. JVM builds ran sequentially,
but short Rust compilation/tests and editing overlapped some samples. They are
useful to expose overhead and large differences, not to establish small speedups.
An isolated rerun is still required for a publishable performance claim.

| Tool | Change | Native full | Sieve full | Sieve selected |
| --- | --- | ---: | ---: | ---: |
| gradle | docs-only | 6.61 (6.32–7.21) | 6.34 (6.23–7.15) | 2.73 (2.62–3.17) |
| gradle | gateway-implementation | 6.95 (6.54–7.08) | 7.08 (6.15–7.39) | 7.05 (6.17–8.47) |
| gradle | tax-transitive | 7.04 (6.47–8.08) | 7.09 (6.53–7.72) | 7.01 (6.70–7.43) |
| maven | docs-only | 4.56 (4.33–5.93) | 6.15 (4.49–8.41) | 1.86 (1.84–4.16) |
| maven | gateway-implementation | 4.58 (4.31–5.13) | 4.32 (4.24–4.51) | 4.01 (3.85–5.70) |
| maven | tax-transitive | 4.51 (4.36–4.68) | 4.53 (4.27–5.06) | 4.42 (4.00–4.89) |

- `gateway-implementation`: checkout only, 5 invocations versus 17 native.
- `tax-transitive`: pricing and checkout, 12 invocations versus 17 native.
- `docs-only`: `NONE`, zero test invocations; native `clean` still runs.

Every timed run passed its independent fixture oracle. Mutation runs deliberately
contain assertion failures; fixture-only failure-ignore flags collect the entire
expected failure set. A missed failure, wrong inventory, unexpected error, or wrong
invocation count aborts the benchmark and removes its summary.

Dependencies were warm and shared; workspaces were fresh. Native and Sieve runs use
the same clean/verify or clean/check lifecycle. Timing includes the child process
and report parsing, but excludes fixture copying, Git setup, Sieve compilation,
checkout, and artifact uploads. These short source-change builds offer little
reliable saving; ranges and startup cost matter. Docs-only changes avoid more work.
This is not evidence of a general CI speedup.

## Real history replay: apache/commons-text

Measured 2026-09-24 on macOS ARM64, Java 17.0.20.1, Maven 3.9.16, with
`sieve replay --commits 30 --run` over the 30 first-parent commits ending at
`8b5fc735`. commons-text is one Maven module with 103 test classes and about 1,900
test cases; its full `verify` takes about 16 s. Configuration: `sieve init`, then
`"class_level": true` and an adopter's ignore list (`*.md`, `*.txt`, `.asf.yaml`,
`.github/**`, `src/changes/**`, `src/site/**`). Both runs of every commit skip the same
report plugins (RAT, japicmp, Checkstyle, SpotBugs, PMD, JaCoCo, Javadoc, CycloneDX,
SPDX) and ignore test failures to collect them all. Per-commit data is in
[replay-commons-text.json](replay-commons-text.json).

| Mode | Commits | Changes | Build time full → Sieve |
| --- | ---: | --- | ---: |
| NONE | 15 | CI action bumps, release notes, site, `.asf.yaml` | 256 s → 13 s |
| SUBSET | 7 | Java sources and tests (1–64 of 103 classes) | 118 s → 73 s |
| ALL | 8 | POM, dependency and plugin changes | 138 s → 136 s |
| **Total** | **30** | | **511 s → 222 s (−57%)** |

Executed test cases fell from 57,743 to 19,822 (−66%). Timings use a monotonic clock
and exclude the laptop's sleep periods; JUnit's wall-clock times in the logs do not.

- **NONE carries most of the saving.** It still starts Maven for `clean` (about 1 s).
  Eight commits touch only `.github/`, six only
  release notes or site sources. Ignoring `.github/**` is an adopter decision: a
  workflow change can alter the JDK or test flags. Before ignore globs applied inside
  module source folders, the six `src/changes`/`src/site` commits ran every test.
- **SUBSET saves less on a fast suite.** The compile step costs a second Maven start, so
  a change reached by 37 classes took 15 s against 16 s. Two `Javadoc` commits still
  selected 39 and 64 classes: selection follows changed sources, not changed bytecode.
- **ALL costs the same as the full suite**; the selection overhead is within noise.
- **No failure was missed, but none could be:** no full run in this window failed. The
  replay shows savings on real history; safety evidence still comes from the fixture
  mutations. A window containing failing commits is needed for real-failure evidence.

One repository and one machine; a slower suite or per-class setup costs (containers,
application contexts) would raise the SUBSET saving, and a multi-module replay remains
open.

## Actual GitHub Actions cost

[Run 35655467667](https://github.com/preacherxp/sieve/actions/runs/35655467667)
measured the existing workflow at `72690f0`, before this implementation. Its base,
`8a4adce`, differs only in workflow and documentation files. The workflow changes
force `ALL`; the selected stage defers testing to the required full stage.

- 23 completed jobs; **2,003 aggregate runner seconds** (33m23s).
- **387 seconds** (6m27s) from earliest job start to latest job completion.
  Queue time before the first job is excluded.
- Selected jobs: Maven 28s, Gradle 43s; Rust build/setup alone took 17s and 16s.
- Full jobs: Maven 204s, Gradle 314s, including 157s/262s of mutation verification.
- Two artifact uploads failed with HTTP 403. The test steps passed. This is a
  completed failed workflow, not a successful validation of the new changes.

The full stage remains required after selected feedback. That design validates
Sieve's correctness and adds CI work; selected feedback time and final workflow
completion are different measurements. Added regression checks have not yet run
on GitHub, so their new aggregate CI cost is not measured here.

## Reproduce

```bash
cargo build --locked --release
for scenario in gateway-implementation tax-transitive docs-only; do
  target/release/sieve fixtures benchmark --tool both --scenario "$scenario" \
    --runs 5 --output validation-results/timing
done
GITHUB_REPOSITORY=preacherxp/sieve bash scripts/ci-cost.sh 35655467667
```

Use `--maven` and `--gradle` for explicit executables and the same JDK as CI.
Cold dependency/image caches, native task-cache hits, larger module graphs,
service timings, and a frequency-weighted replay of real commits remain separate
experiments. Docker was unavailable locally; no container-time saving is claimed.

## Single-module setup: reproduce no gain, then select test classes

Reviewed 2026-09-30: module selection cannot skip any tests when a project has only
one module. The bytecode selector and native test filters already support skipping
unrelated test classes. Set `"class_level": true` for the measured workload below;
`init` keeps it opt-in because cheap suites can become slower. `refresh` preserves
the choice. The sample reuses the existing selector rather than introducing a second
selection algorithm.

[`samples/selective-performance`](../samples/selective-performance/README.md) has a
fast price test and an unrelated test with a configurable delay standing in for
expensive application/container setup. Changing `Price` selects its only module,
so module selection executes both tests and does no less work than native full.
Class selection executes only `PriceTest`.

Measured on macOS ARM64, Java 17.0.20.1 and Maven 3.9.16, using the release build
at `48209306b4301bbfac09acaac9293b9dd9dd917a` plus working-tree changes. Each condition
has one warmup and five samples, with alternating execution order and warm shared
dependencies. JVM builds ran sequentially. Seconds are **median (minimum–maximum)**:

| Unrelated setup delay | Native full | Module selection | Class selection |
| --- | ---: | ---: | ---: |
| 6 seconds | 7.412 (7.373–7.453) | 7.457 (7.451–7.590) | 2.306 (2.179–2.325) |
| 0 seconds | 1.377 (1.364–1.400) | 1.426 (1.411–1.468) | 2.206 (2.186–2.223) |

The six-second case goes from **no useful module-level saving to 69% lower wall
time** with class selection. Both full and module runs execute two test cases;
class selection executes one. The zero-delay case is **60% slower than full**
with class selection: the second build-tool startup costs more than skipping a
trivial test saves. Leave `"class_level"` off for cheap suites. Class selection
does not remove the two-build overhead or guarantee a performance gain.

Every sample's executed test cases and failures are verified from Maven XML,
independently of the selection report. In both workloads, an unavailable Git base
fell back to `ALL` and executed both tests. A deliberately incorrect price calculation
failed the same `PriceTest` in native full and selected runs; both returned a failure
exit code. The standard Rust suite (69 tests), formatting, Clippy, and the real
Maven/Gradle class-selection integration check passed. Gradle's wrapper needed access
to the existing build cache outside the sandbox. No GitHub Actions execution was
performed and no CI workflow was changed.

Raw samples, test inventories, failure checks and tool versions are in
[selective-performance-results.json](selective-performance-results.json). Logs and
selection reports remain in the ignored `validation-results/selective-performance/`
and `validation-results/selective-performance-zero/` directories. These synthetic
measurements include Sieve, compilation, JVM startup and tests; they exclude setup,
checkout, installation and later CI steps. No real service startup or cold-cache
saving is claimed.

```bash
cargo build --release --locked
python3 scripts/benchmark-selective-performance.py --maven /path/to/mvn
python3 scripts/benchmark-selective-performance.py --maven /path/to/mvn \
  --delay-ms 0 --output validation-results/selective-performance-zero
```

### Class selection in one build (2026-10-06)

Measured 2026-10-06 on macOS ARM64, JDK 21.0.7 and Maven 3.9.11, after class selection
moved inside the build that runs the tests ([ADR 0006](adr/0006-select-maven-test-classes-in-the-build.md)),
with the same script: one warmup and five samples per condition, alternating. Seconds,
**median (minimum–maximum)**:

| Unrelated setup delay | Native full | Module selection | Class selection |
| --- | ---: | ---: | ---: |
| 6 seconds | 7.481 (7.466–7.496) | 7.530 (7.520–7.534) | 1.515 (1.511–1.524) |
| 0 seconds | 1.449 (1.439–1.456) | 1.517 (1.499–1.551) | 1.512 (1.508–1.577) |

Class selection now costs what module selection costs on the trivial suite, instead of a
second Maven start, and saves 80% with the six-second setup. The deliberately incorrect
price calculation failed `PriceTest` in both the native and the class-selected run, and an
unavailable base still ran both tests. The JDK and Maven differ from the table above, so
compare within each table. On the Gradle fixture (`unrelated` mutation, Gradle 9.6.1 without
a daemon, four alternating runs), the same change took a class-level run from 7.31–7.53 s
to 4.54–4.59 s.

## Local mode on a slow single-module service: commit walks

Measured 2026-10-01 on macOS ARM64 (12 cores), JDK 24.0.1, Maven 3.9.11 and Gradle 8.14
(daemon), Docker 29. The benchmark is a purpose-built Spring Boot 3.5 teleconsultation
service (Java 21 bytecode with Kotlin reporting, PostgreSQL and Kafka through
Testcontainers, 233 tests in 62 classes) whose 35-commit history was written and frozen
before Sieve ran on it. Its integration tests extend a base class with `@DirtiesContext`,
so each context test class starts Spring, PostgreSQL and Kafka. The same sources build
with Maven and Gradle. A native full build takes 103–232 s per commit. Raw data:
[walk-bench-clinic-maven.json](walk-bench-clinic-maven.json),
[walk-bench-clinic-gradle.json](walk-bench-clinic-gradle.json).

`sieve replay --walk --plant --commits 20` applied the last 20 commits in order to one
working tree, ran `sieve run --base PARENT` against a native build of the same tests
(Maven `verify`; Gradle's `Test` tasks without linters), and planted one bug per commit
with changed main code. Seconds, totals per commit kind:

| Commits | Maven native | Maven Sieve | Gradle native | Gradle Sieve |
| --- | ---: | ---: | ---: | ---: |
| 4 narrow (test-only, docs, CI, a failing test rerun) | 623 | 80 (−87%) | 663 | 89 (−87%) |
| 14 wide (component, configuration, migration, wiring) | 2,281 | 2,071 (−9%) | 2,364 | 2,305 (−2%) |
| 2 build inputs (POM, Kotlin version) | 311 | 324 (+4%) | 293 | 305 (+4%) |
| **20 total** | **3,215** | **2,475 (−23%)** | **3,319** | **2,698 (−19%)** |

- **Edits the records can narrow pay off most.** A test change ran 1–3 tests in 7–10 s
  instead of 110 s. A bug planted in a method body ran 1–13 tests in 2–21 s, and failed.
- **Spring wiring limits the rest.** `application.yml`, a Flyway migration, a constructor,
  or a Spring Data repository method is read or wired by every context, so every context
  test reruns; with `@DirtiesContext` each of them restarts its containers. Removing
  `@DirtiesContext` at HEAD cut the native Maven build from 135 s to 99 s (−27%) and
  broke one test that read another test's Kafka events: test isolation is the other lever.
- **No real failure was missed.** Maven reported 2 missed failures, both from a test
  whose result depended on test order, before the commit that fixed it. Gradle reported
  4: two were PostgreSQL connection drops at container start in the native runs, and two
  came from a planted bug that did not compile, which the walk did not yet recognize on
  Gradle (fixed since). Planted bugs were detected in 11 Maven and 10 Gradle commits.
- Earlier planted-bug runs selected every test: planted runs added a failure-ignore flag
  that normal runs lacked, which changed the records' invocation context. All runs of a
  walk or catalog now share the flag; walks and catalogs from before 2026-10-01 should be
  repeated.

One benchmark and one machine, built by the same author as the tool; a service with
shared contexts or fewer wiring edits will show different shares.

## Construction is not use: the same walks after ADR 0004

Measured 2026-10-02 on the same machine, benchmark, 20 commits, and procedure
(`sieve replay --walk --plant --commits 20`), after [ADR 0004](adr/0004-construction-is-not-use.md):
constructing a component no longer counts as using it, wiring is compared per member,
configuration files per key, and appended inert Flyway migrations rerun nothing. Raw data:
[walk-bench-clinic-maven-2026-10-02.json](walk-bench-clinic-maven-2026-10-02.json),
[walk-bench-clinic-gradle-2026-10-02.json](walk-bench-clinic-gradle-2026-10-02.json).
Seconds, totals per commit kind; the 2026-10-01 Sieve column is the walk above.

| Commits | Maven native | Maven Sieve 10-01 | Maven Sieve 10-02 | Gradle native | Gradle Sieve 10-01 | Gradle Sieve 10-02 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 narrow | 660 | 80 | 84 (−87%) | 642 | 89 | 66 (−90%) |
| 14 wide | 2,288 | 2,071 | 1,145 (−50%) | 2,326 | 2,305 | 1,133 (−51%) |
| 2 build inputs | 362 | 324 | 362 (±0%) | 328 | 305 | 320 (−2%) |
| **20 total** | **3,310** | **2,475** | **1,591 (−52%)** | **3,296** | **2,698** | **1,520 (−54%)** |

- **Wide commits now run the tests that executed the change.** Across the 14 wide commits,
  test classes run fell from 337 to 163 of 955 (Maven) and from 335 to 163 of 857 (Gradle).
  On Maven, test classes run per commit (10-01 in parentheses): a new endpoint and
  constructor dependency, 5: the 3 tests that call the controller, its edited unit test,
  and the new test (21); a repository query for the CSV import, 3 (38); a changed
  `clinic.reminders.window`, the 2 tests that ran the reminder job (one while the job's
  schedule fired during it) and a test that had failed (27); two new indexes, only the test that had failed (22); a Kotlin body edit, 2
  (21; Kotlin's line map had made it a structural change).
- **What still runs widely is what the tests ran.** A booking, notification, or template
  change is executed by most integration tests; a `spring.datasource.*` key is read by the
  framework; a migration with a foreign key, or an edit of the integration-test base class,
  reaches every context test; build-input edits still select everything (issue 22).
- **No real failure was missed.** Maven reported 3 missed failures: two from the
  order-dependent `PatientApiIT` before the commit that fixed it (as on 10-01), one from a
  PostgreSQL SSL handshake failure at context start in a native run. Gradle reported 1, a
  PostgreSQL connection drop at context start in a native run. Planted bugs were detected
  in 11 commits on each tool (10-01: 11 and 10).
- The startup check did not run in either walk: every commit with a narrowed change also
  selected a full context test, or one had passed since the change.

One benchmark and one machine, built by the same author as the tool.

## Local mode with parallel test classes (2026-12-22)

A generated single-module Maven project: 350 JUnit Jupiter classes run concurrently, each
calls 3 production classes, reads 5 resource files and sleeps 20 ms. Wall time of the
whole command, median of three alternating rounds on macOS ARM64 with Maven 3.9.16 and
JDK 22.0.2; the rounds differ by at most 0.2 s.

| Command | 0.5.0 | 0.6.0 |
| --- | ---: | ---: |
| `mvn test`, without Sieve | 3.2 s | 3.2 s |
| `sieve run --records`, first run | 11.6 s | 3.8 s |
| the same after an edit to one method | 16.0 s, 350 classes | 2.9 s, 3 classes |
| Size of `.sieve/` | 252 MB | 4.7 MB |

0.5.0 stored the evidence of all overlapping classes with each of them. 0.6.0 attributes it by
thread ([ADR 0008](adr/0008-attribute-evidence-to-modules-and-threads.md)). These tests do
all their work on the test's own thread, which is the best case.

## Recording cost in small methods (2026-12-22)

A generated single-module Maven project whose 6 test classes spend their time in iterators
over methods of one line, the worst case for method probes. Wall time of the whole command in
seconds, median of three rounds (two for the last two rows), alternating order, on macOS ARM64
with Maven 3.9.16 and JDK 22.0.2. Recording is `sieve run --ci --full`.

| Test classes, JVM option | `mvn clean test` | Recording before | Recording in 0.7.0 |
| --- | ---: | ---: | ---: |
| one at a time, `-XX:TieredStopAtLevel=1` | 4.0 | 9.7 | 9.0 |
| in parallel, `-XX:TieredStopAtLevel=1` | 2.0 | 23.1 | 3.5 |
| one at a time | 1.7 | 4.8 | 3.7 |
| in parallel | 1.8 | 3.1 | 2.5 |

Parallel tests looked up each thread by its identity hash code, which took about 250 ns per
method call; Java 19+ now uses the thread's id. Java 17 and 18 keep the hash code. A selecting
`--ci` run has no probes: when every class had to run again on an earlier version of this
project, it took 5.3 s against 4.7 s for Maven alone and 10.4 s with recording.

## JavaScript and TypeScript: Jest and Vitest replays (2026-10-08)

`sieve replay --run` over the last 30 first-parent commits of two single-package projects
(ADR 0007), with the source roots `sieve init` proposed, on an Apple M4 Pro, macOS 26.6,
Node 22.15. Each commit ran the full suite and the selection from clean trees; dependency
installs are excluded from the timings.

| Project | Runner | Roots | ALL / SUBSET / NONE | Full s | Selected s | Cases full → selected | Missed |
|---|---|---|---|---|---|---|---|
| react-hook-form `e76876b` | Jest 30.4 | `src` | 2 / 28 / 0 | 86.7 | 88.5 | 44,635 → 29,091 | 0 |
| i18next `edaea71` | Vitest 4.1 | `src`, `test` | 17 / 8 / 5 | 39.8 | 29.5 | 29,297 → 23,031 | 0 |

- **No failure was missed, but none could have been.** Every replayed commit passed its full
  suite, so this shows no false failure and measures time; the oracle in
  [`projects/js`](../projects/js) carries the safety claim until planted bugs exist for JS.
- **Selection does not pay on suites this fast.** react-hook-form's full Jest run takes about
  3 s; selecting a third fewer cases saved nothing once the runner query (about 0.5 s) was
  added. Test-only commits ran 1 test file in 1.3 s instead of 2.8 s, but most commits touch
  core modules that 53–57 of its 124 test files import.
- **i18next's savings came from `NONE`.** Five documentation commits skipped a 1–2 s suite.
  Most other commits change files outside the source roots: the committed bundle
  `i18next.js`, `index.d.ts`, and `package-lock.json` at the root select every test.

Two small, fast suites on one machine; the measurement for slower suites (minutes of Jest
with `ts-jest`) is still open.
