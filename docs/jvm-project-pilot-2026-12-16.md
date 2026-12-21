# Sieve on eight Java and Kotlin projects

16 December 2026 · Local macOS arm64 pilot, class-level selection.

**The [follow-up](#precision-follow-up) reproduced all 66 failures and skipped
635 of 10,681 cases on production edits, up from 205.** On test-only edits,
selected cases fell from 8,895 to 4,683. The [production-selection analysis](jvm-production-selection-2026-12-16.md)
compares these results with local test records and measures the time saved
by running smaller sets of test classes.

In the initial production runs, five of eight projects
ran as many cases as their full reference. On Joda-Time, two of the failures
were confirmed by independent XML inspection only. Sieve accepted the reports
for the other seven projects: **64 of 64** failing cases reproduced.

[Configurations and results](jvm-project-pilot-2026-12-16.json) include the
exact revisions, each `impact.json`, build tasks, selection reasons, test
counts, failing case names and release binary digest. The tables below show
the initial measurements.

## Production edits

Each checkout first passed its full test task. We then reintroduced a defect
in production code without touching its tests. We ran the same revision and
tasks with `--full` and `--base HEAD`. Both commands returned 1 for every
defect. The last column counts individual failures and errors, not classes.

| Project at tested revision | GitHub stars | Main files | Build | Mode | Full → selected cases | Failures reproduced |
| --- | ---: | ---: | --- | --- | ---: | ---: |
| [jsoup](https://github.com/jhy/jsoup/tree/d90d57521d931db7bf7ee464a4c0a1a9293db088) | 11,433 | 105 | Java/Maven | MODULES | 2,648 → 2,648 | 3/3 |
| [JSON-java](https://github.com/stleary/JSON-java/tree/5d39c6f0b75cd16f9ce780445d7966836cd54b5e) | 4,730 | 26 | Java/Maven | SUBSET | 832 → 825 | 3/3 |
| [Commons CLI](https://github.com/apache/commons-cli/tree/620582c3e8a5d8545651f283cdbde49bd75176d8) | 394 | 36 | Java/Maven | MODULES | 941 → 941 | 3/3 |
| [Joda-Time](https://github.com/JodaOrg/joda-time/tree/21de5266d166b555a0cef56343c9c18cfa5c7a01) | 4,978 | 166 | Java/Maven | MODULES | 4,261 → 4,261 | 2/2¹ |
| [Jackson Kotlin 2.21.9](https://github.com/FasterXML/jackson-module-kotlin/tree/c72fc4e1a886158b4ae1e7b8a4be37caf7024b7d) | 1,185 | 23 | Kotlin/Maven | MODULES | 691 → 691 | 30/30 |
| [Spring Petclinic Kotlin](https://github.com/spring-petclinic/spring-petclinic-kotlin/tree/c8a715b8d1f4cf03b4fee687ea61eed0f3dd26ae) | 397 | 24 | Kotlin/Gradle | SUBSET | 54 → 39 | 9/9 |
| [Ktorm](https://github.com/kotlin-orm/ktorm/tree/1f0fd021a2a5679dd0ea066aed147973c695e77f) | 2,340 | 133 | Kotlin/Gradle | MODULES | 242 → 59 | 14/14 |
| [KotlinPoet 1.14.2](https://github.com/square/kotlinpoet/tree/cfacd265062785a143e8540eca275999ff78ad43) | 4,159 | 68 | Kotlin/Gradle | MODULES | 1,012 → 1,012 | 2/2 |

¹ Joda-Time reports `org.joda.time.chrono.gj.MainTest.testChronology` twice.
The [strict reader](../src/reports.rs#L86) rejects this even on the passing
baseline. Both failing `TestPeriodFormatterBuilder` methods were unambiguous.
Do not treat this project as validated replay evidence.

Stars are a snapshot of GitHub repository metadata. Main files count tracked
`.java` and `.kt` files under `src/main` across the checkout, including build
logic. This is a deliberately small sample, not a random sample of changes.
Ktorm covers **core and SQLite only**, excluding external database suites.
KotlinPoet uses its JVM release because current multiplatform builds are outside
Sieve's supported layouts. Jackson uses a released line rather than a snapshot.

## Test-only edits

We restored the passing production sources and appended `Pilot` to one existing
test method name in each checkout. Both runs passed and reported the renamed
test in every project. Five projects ran fewer cases. On the seven projects
with readable reports, the combined count fell from **6,420 to 4,634**.

| Project | Mode | Full → selected cases | Full → selected seconds |
| --- | --- | ---: | ---: |
| jsoup | MODULES | 2,648 → 2,648 | 10.404 → 9.725 |
| JSON-java | MODULES | 832 → 832 | 3.105 → 3.327 |
| Commons CLI | SUBSET | 941 → 231 | 5.622 → 4.352 |
| Joda-Time | SUBSET | 4,261 → 4,261 | excluded¹ |
| Jackson Kotlin | SUBSET | 691 → 4 | 23.509 → 20.147 |
| Spring Petclinic Kotlin | SUBSET | 54 → 3 | 8.816 → 3.232 |
| Ktorm | MODULES | 242 → 59 | 7.518 → 6.183 |
| KotlinPoet | MODULES | 1,012 → 857 | 21.117 → 14.812 |

These are **one warm pair per project**, timed from CLI start to exit, run
sequentially with no detected downloads. Four projects ran full first, four
selected first. The seven usable pairs totaled 80.091 s full and 61.778 s
selected. A single pair cannot establish a typical speedup. In particular,
Jackson skipped over 99% of cases but still spent 20 seconds on the selected
build. Joda-Time's `SUBSET` named three classes, but its `TestAllPackages`
suite still ran all cases. Inspect execution reports rather than inferring
savings from the proposed mode.

## What broadened selection

- **Documentation counted as runtime input.** Commons CLI's `src/site/xdoc/release_1_3.xml`
  names `DefaultParser`. Joda-Time's `src/changes/changes.xml` names `DateTimeZone`.
  Both triggered [resource scanning](../src/classes.rs#L628). Jackson's service
  registration, in contrast, is a runtime reference to `KotlinModule`.
- **Annotation detection was conservative.** Reverting the jsoup fix removed
  a `@Nullable` helper. KotlinPoet changed alias handling without removing a
  discovery annotation. Its `CodeWriter.kt` contains string templates and
  `this@CodeWriter`, enough to trigger the [uncertain-source fallback](../src/cosmetic.rs#L33).
  Even renaming a test method hit this fallback in jsoup and JSON-java:
  both test files contain Unicode escapes and `@Test`.
- **Module selection helped even when class selection could not narrow.**
  A reference in Ktorm's `buildSrc` caused class-level fallback. The selected
  SQLite module still excluded 183 core cases. That one edit accounts for
  183 of the 205 cases skipped across all eight projects.

## Precision follow-up

We reran both edits on each pinned revision with the same configuration. The
[updated results](jvm-project-pilot-2026-12-16-followup.json) record the new
release binary digest, modes, reasons and XML counts. Full references matched
the original inventories. Every renamed test ran, and all eight selected
production builds exited 1 with the same failing case names and statuses as
their full references. Projects ran concurrently, so we compare counts here.

| Project | Production: before → after | Test-only: before → after |
| --- | ---: | ---: |
| jsoup | 2,648 → 2,648 | 2,648 → 39 |
| JSON-java | 825 → 825 | 832 → 42 |
| Commons CLI | 941 → 527 | 231 → 231 |
| Joda-Time¹ | 4,261 → 4,261 | 4,261 → 4,261 |
| Jackson Kotlin | 691 → 691 | 4 → 4 |
| Spring Petclinic Kotlin | 39 → 39 | 3 → 3 |
| Ktorm | 59 → 59 | 59 → 59 |
| KotlinPoet | 1,012 → 996 | 857 → 44 |
| **All eight** | **10,476 → 10,046** | **8,895 → 4,683** |

On the seven projects accepted by the strict reader, Sieve reproduced **64/64**
failures, running **5,785 of 6,420** cases on production edits and **422 of
6,420** on test edits. Each project contributes just one edit of each kind.

- Maven's effective resource roots distinguish Commons CLI's site from runtime
  configuration. A separate [native check](../tests/native.rs) registers the
  same site as a test resource and verifies that it widens selection again.
- The source comparison now handles non-ASCII escapes in quoted strings,
  escaped dollar signs and simple Kotlin templates. The jsoup production edit
  still removes `@Nullable`. Sieve reports that count change separately from
  uncertain syntax and keeps the module.
- Joda-Time now reports `MODULES` for both edits. The reached JUnit 3 suite
  adds child suites programmatically, bypassing file exclusions. Replacing it
  with direct execution of the children would change native test discovery.
  The duplicate XML identity remains a separate limitation.

### Jackson Kotlin compilation

We timed a separate sequential run of the same four selected tests. With
`--task clean --task test` they took **20.681 s**. With the [incremental
Maven recipe](reference.md#explicit-native-tasks) they took **4.316 s** after
a **22.976 s** clean full run to populate the cache. The incremental production
probe still ran all 691 cases, reproduced all 30 failures and errors, and exited
1 in 6.812 s. The service registration still requires module selection.

Order was clean cache population, incremental test rename, incremental
production defect, then clean test rename. We restored the prior edit each
time, used `-q -o` and verified identical case outcomes against clean runs.
This is one local comparison of two build commands, not a general speedup
estimate. The incremental benefit requires reusing build output.

## Reproduction

Use an isolated checkout of the linked revision and the tested Sieve source
build. The release binary was built from the working tree based on `d3f8839`
with the JVM feedback changes. Run `sieve init` once, inspect the graph, set
`"class_level": true` and commit the configuration locally. The JSON file
contains the exact configurations used; regenerate them for other revisions.

```sh
# Inspect a tested configuration from the Sieve repository.
jq '.projects["spring-petclinic/spring-petclinic-kotlin"].impact' \
  docs/jvm-project-pilot-2026-12-16.json
```

All projects used Temurin 17.0.21.1+2. Maven 3.9.16 used explicit `clean test`
with `-q`; Joda-Time also needed `-Dmaven.compiler.source=8 -Dmaven.compiler.target=8`
because the project targets Java 5. Gradle used `clean test` with
`--no-build-cache --continue --max-workers=3` on 9.6.1 for Petclinic and 8.13
for KotlinPoet and Ktorm. For Ktorm the tasks were `clean :ktorm-core:test
:ktorm-support-sqlite:test`. These are test-task comparisons, not complete
`verify`, `check` or hosted CI runs.

For jsoup, Commons CLI, Joda-Time, Jackson and KotlinPoet, reverse only the
production part of `upstream_fix` from the accompanying JSON. For example,
from the configured jsoup checkout:

```sh
fix=659b7d27d32a9bbe082bcc19224693bc1e957b4d
git diff "$fix^" "$fix" -- src/main | git apply -R
sieve run --full --executable mvn --task clean --task test --output ../full.json -- -q -o
# Collect the XML before the next clean. Both runs should fail.
sieve run --base HEAD --executable mvn --task clean --task test --output ../selected.json -- -q -o
```

Use `kotlinpoet/src/main` for KotlinPoet. For JSON-java, reproduce the two
behavior changes from `564acf4` without reverting the file's line endings:
replace `refs.replace("+", "%2B")` with `refs` and remove `.replace("+", "%20")`
from `JSONPointer.java`. Two synthetic defects complete the set: invert
`it.name == text` in Petclinic's `PetTypeFormatter.kt`, and replace
`expr.offset ?: 0` with `(expr.offset ?: 0) + 1` in Ktorm's `SQLiteFormatter.kt`.

The passing baseline populated dependencies. Subsequent builds ran offline.
We compared native XML by report directory, class, case name and failure/error
status, retaining duplicate counts and excluding skipped cases. KotlinPoet's
parameterized `TaggableTest` prints object identity hashes; these suffixes were
normalized only for inventory checks. Failure names were compared exactly.
Production probes ran concurrently across projects, so their times are omitted.
