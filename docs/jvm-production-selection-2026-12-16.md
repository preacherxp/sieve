# Where JVM production selection can save time

16 December 2026 · Follow-up to the [eight-project pilot](jvm-project-pilot-2026-12-16.md#precision-follow-up).

**Static method selection was not worth shipping.** On [40 production commits](#production-history),
the method proposal saved no additional cases beyond class selection. The experiment
(`--observe --method-cache`) was removed before 0.4.0; commands below that use it
record how these numbers were produced and do not run on released versions. Counting
explicit callers alone would have missed seven of nine Petclinic failures.
The [precomputed filters](#what-smaller-test-sets-are-worth) below measure
the opportunity. [Local method execution](#local-method-execution) uses
evidence from actual passing tests instead.

## What existing local records achieve

I ran a passing baseline and then the original production regression in each
eligible checkout with `sieve run --records`. These are developer-machine
experiments, not a proposal to turn on records in CI. On the four projects
where Sieve obtained usable records, all **39 failing cases** returned with
the same names and failure/error statuses. The selected case inventory was
also a subset of the static run in each project.

| Production regression | Full cases | Static | Local records | Matched failures |
| --- | ---: | ---: | ---: | ---: |
| JSON-java: URI fragments | 832 | 825 | 290 | 3/3 |
| Commons CLI: parser properties | 941 | 527 | 319 | 3/3 |
| Jackson Kotlin: unsigned serialization | 691 | 691 | 355 | 30/30 |
| jsoup: cloning cached children | 2,648 | 2,648 | 2,512 | 3/3 |
| **Total** | **5,112** | **4,691** | **3,476** | **39/39** |

That is 25.9% fewer executions than static selection on these four edits.
It is not a time estimate. Record collection has a cost, and local mode
reuses build output. The other four projects cannot be folded into this number:

- **Petclinic Kotlin:** static ran 39 cases. Local mode ran all 54, including
  the nine failures, because a Spring probe failed. It discarded incomplete
  evidence and disabled the no-build shortcut.
- **Joda-Time:** local mode stopped on the passing baseline's duplicate XML
  identity. Its nested suite also bypasses file-level filters. These are
  independent issues: accepting duplicate IDs would not filter the suite.
- **Ktorm and KotlinPoet:** multi-module builds are outside local mode. All
  four selected Ktorm SQLite test classes had failures. Even a perfect
  class-level selector needs all 59 cases in those classes for this defect.

## Why class reach is too broad

[Static selection](../src/classes.rs) follows references to a changed class
through its callers. A caller then becomes affected as a whole. JSON-java's
`JSONArray` and `JSONObject` both construct a `JSONPointer` in their string
query methods. A test of number handling can therefore be selected without
calling any query method. The local records instead identified six test
classes that executed the changed string constructor. Commons CLI's eleven
selected classes all had evidence of calling `DefaultParser.handleProperties`.

I checked whether simply removing fallbacks would help, using the existing
class graph against compiled pilot outputs. These are inventory projections,
not executed runs or instructions to suppress these checks:

- **jsoup:** bypassing the source-level `@Nullable` removal check would still
  reach 2,620 of 2,648 cases. The original edit removes a method from `Element`.
- **Jackson Kotlin:** even ignoring all resource references, including the real
  service registration, would still reach 684 of 691 cases.
- **KotlinPoet:** starting only at top-level classes from `CodeWriter.kt`
  instead of all its compiled classes still reached 996 cases. The same
  experiment on JSON-java still reached 825.

### jsoup: a method edit versus a structural change

I kept `Element.cloneAttributes()` in place and deleted just the two statements
that clear `childElsKey` and `childElsMod` on the clone. That produced a
**different defect**: the original three failures plus `ElementTest.shadowChildrenOnClone`.
The full run executed 2,648 cases, static selection ran 2,620, and local
records ran **948** in ten classes. All three builds exited 1 with the same
four failing cases. Each selected class in local mode had executed the helper.

The original edit removed the helper and changed `Document` too. For 51 of
61 selected classes, local mode cited a structural change to `Element`.
The body-only result shows why these edits should be measured separately.

### Petclinic: two reasons the agent discarded records

I tested the following changes in an isolated copy of Sieve. Neither is in
the pilot binary.

1. The [transformer](../agent/src/sieve/agent/Transformer.java) expects three
   arguments to `getObjectFromFactoryBean`. The Spring Beans 7.1.0 jar used
   here has an extra `Class` argument before the bean name. Updating the
   descriptor and the exception handler's local variable types removed the
   hook error but still left the run without usable records.
2. The [invocation probe](../agent/probe/sieve/probe/Probe.java) then reported
   `NoSuchMethodException` looking for `OwnerRepository.findByLastName` on
   `SimpleJpaRepository`. The trial resolved an implementation only when the
   target implemented the declaring interface. Otherwise it recorded the
   interface method. Both `OwnerRepositoryTest` and `PetclinicIntegrationTests`
   retained the `findByLastName` invocation.

After a clean 54-case baseline, the trial ran **12 cases** across
`PetControllerTest` and `PetTypeFormatterTest` for the pilot's formatter
edit. All **nine failures** matched the full run.

As a separate check, I changed `LIKE :lastName%` to `NOT LIKE :lastName%`
in the repository query. The trial ran **40 of 54 cases** and reproduced all
three failures in the clean full run. Structural and Spring wiring changes
triggered this selection, so the query result alone does not prove that the
interface invocation was recorded. I checked the records directly as well.
One earlier baseline in a reused checkout had three unrelated HTTP 400
responses (`Invalid Upgrade header`). I discarded that comparison and ran
the query experiment from a fresh, passing 54-case baseline.

The [integrated results](#integrated-local-results) below repeat both checks
with the updated agent.

## What smaller test sets are worth

For JSON-java I manually traced calls to `JSONPointer(String)`, `toURIFragment`
and the `query`/`optQuery` wrappers on `JSONObject` and `JSONArray`. The six
test classes found in compiled method references matched local records:
`CookieListTest`, `EnumTest`, `JSONArrayTest`, `JSONObjectTest`,
`JSONPointerTest` and `JSONStringerTest`. This was a targeted check, not a
general static method selector.

For jsoup I used the 68 and ten top-level test classes from the body-only
run's static and local XML reports. Using the raw static proposal with
`-Dtest` also ran 158 integration cases outside the original `test` task's
inventory. I excluded that attempt and used the executed class lists instead.

For each project I ran the two precomputed lists through the same Maven
command, once each to warm up, then three times each, alternating order by
pair. Each timed build exited 1 with all of that defect's failures. Native
XML matched the expected inventory for each filter.

| `mvn -q -o clean test -Dtest=<comma-separated classes>` | Samples (seconds) | Median |
| --- | --- | ---: |
| JSON-java, static, 825 cases | 2.648, 2.633, 2.611 | 2.633 s |
| JSON-java, method-based, 290 cases | 2.440, 2.442, 2.407 | 2.440 s |
| jsoup, static, 2,620 cases | 8.439, 8.307, 8.250 | 8.307 s |
| jsoup, local records, 948 cases | 5.299, 5.397, 5.331 | 5.331 s |

These timings include Maven startup and compilation but exclude Sieve and
the cost of computing either filter. Compiling a second checkout to obtain
a method diff risks costing more than it saves.

## Integrated local results

The agent now handles both FactoryBean signatures and retains proxy-only
interface calls. With the integrated agent, two fresh Petclinic checkouts
each passed all 54 baseline cases. The formatter edit ran **12/54** in
5.559 s and reproduced **9/9** failures. The query edit ran **40/54** and
reproduced **3/3**. Both selected runs exited 1. Unknown hooks still
invalidate the evidence.

On Jackson Kotlin, `sieve run --records --with kotlin-incremental -- test -o -q`
ran exactly the same four renamed-test cases as local mode without the option.
Feedback time was **21.476 s → 7.730 s**. The clean 691-case runs took
25.201 s without the option and 25.874 s on switching it on. The subsequent
production defect executed 355 cases in 10.989 s, returned exit 1 and matched
all 30 failures and errors. These are single local observations with other
work on the machine. The [earlier static comparison](jvm-project-pilot-2026-12-16.md#jackson-kotlin-compilation)
used different commands and no recording agent.

## Production history

For each project, I took the last 20 first-parent commits touching
`src/main/java` at the pilot revision, including mixed source/test changes
and documentation inside Java files. I compared each with its first parent.
Both passes through the history ran the full native `clean test` graph.
All 40 inventories matched exactly between passes; all builds passed.
This window provides **no failure-retention evidence**.

| Project | Full XML cases | Earlier static | Revised static | Method proposal incl. fallbacks |
| --- | ---: | ---: | ---: | ---: |
| JSON-java | 15,920 | 15,050 | 13,467 | 13,467 |
| jsoup | 49,574 | 46,831 | 46,466 | 46,466 |
| **Total** | **65,494** | **61,881** | **59,933** | **59,933** |

Only the full column counts execution. The other columns count non-skipped
cases whose top-level classes would run, using the same XML inventories.
The reduction of **1,948 cases across 23 commits** came from recognizing harmless Java escapes
such as `\u0000` in literals, literal `\\u` text and non-delimiting escapes
in comments. The earlier comparison could not verify annotations in those
files and retained whole modules. The revised comparison still rejects
escapes that can introduce quotes, line breaks or comment delimiters.

- Both projects had eight body-change proposals. All 16 widened to the same
  executed-case inventory as static selection.
- Ten revisions per project changed structure, including two jsoup class
  inventory changes. One JSON-java revision changed no production method
  hash and one changed build configuration. One jsoup revision removed a
  `@Test` occurrence and another was a Javadoc-only change. These 24 retained
  the static decision. No matching passing base was missing.

### Failure checks

On JSON-java revisions `babc520380` and `6527427aad`, I also ran the actual
selected builds. Their 40 and 45 passing cases matched the projected XML.
Reversing only each commit's `src/main/java` diff while keeping its tests
produced **2/2 failures in 40 of 807 cases** and **3/3 in 45 of 812**.
On jsoup `8171849197`, the same check passed with 2,314 cases and then
reproduced **2/2 failures in 2,314 of 2,342 cases**. All three selected
regression builds exited 1 with the exact failure identities from full runs.

The method experiment records
two sets before native execution. Here each is projected against the full
XML for the original regressions and the extra jsoup control. The last column
counts failures covered by the widened proposal or its static fallback.

| Regression | Full | Static | Explicit callers only | Widened | Failures covered |
| --- | ---: | ---: | ---: | ---: | ---: |
| JSON-java | 832 | 825 | 290 | 825 | 3/3 |
| Commons CLI | 941 | 527 | 385 | 527 (resource fallback) | 3/3 |
| jsoup original | 2,648 | 2,648 | — | 2,648 (module fallback) | 3/3 |
| jsoup body change | 2,648 | 2,620 | 2,457 | 2,620 | 4/4 |
| Petclinic formatter | 54 | 39 | 3 | 39 | 9/9 |

The three explicit Petclinic cases included only **two** failing cases.
The controller tests reach the formatter through Spring. On JSON-java,
reflection and implicit callbacks bring the broader set back in. These
results rule out using `resolved_callers` as a filter. Before allowing method
proposals to skip tests, require both retained failures in actual selected
builds and a lower median feedback time including selection and cache lookup.

### End-to-end feedback time

I ran one warm-up pair and three timed pairs per comparison, alternating
the order. Each sample covers the entire `sieve run` with Maven `clean test
-o -q`, including the Git and build-graph checks.

| JSON-java run | Seconds | Median |
| --- | --- | ---: |
| `6527427aad` vs. parent, earlier selector, 812 cases | 4.195, 4.069, 4.243 | 4.195 s |
| Same commit, revised selector, 45 cases | 3.614, 3.595, 3.626 | 3.614 s |
| Pilot URI defect, ordinary observation, 832 cases | 3.063, 3.061, 3.057 | 3.061 s |
| Same defect, observation with a matching method cache | 3.776, 3.086, 3.065 | 3.086 s |

The actual selected build saved **0.581 s** on the JSONML change. The two
observation commands produced identical static proposals, XML and all three
failures, with a **0.025 s** median difference. The latter includes reading
the cache, not populating it; the small sample and one slower run make that
difference an imprecise estimate of overhead.

## Local method execution

I compared class records with `--records --with test-methods` using release
`c1142b74c324`. Each checkout started with a passing run using the same flags
as its regression run. I compared the actual non-skipped XML cases with the
full reference, including multiplicity, failure versus error, and exit status.
The jsoup control below is the [body-only edit](#jsoup-a-method-edit-versus-a-structural-change),
not the original structural regression.

| Regression | Full | Class records | Method records | Failures retained |
| --- | ---: | ---: | ---: | ---: |
| JSON-java, URI fragments | 832 | 290 | 290 | 3/3 |
| Jackson Kotlin, unsigned serialization | 691 | 355 | 355 | 30/30 |
| Commons CLI, parser properties | 941 | 319 | 304 | 3/3 |
| jsoup, clone body | 2,648 | 948 | 751 | 4/4 |
| jsoup `12390349fa`, self insertion | 2,336 | 968 | 868 | 2/2 |
| jsoup `118acb619e`, attribute equality | 2,368 | 702 | 633 | 5/5 |
| **Total** | **9,816** | **3,582** | **3,201** | **47/47** |

All six selected builds exited 1 in each mode. Method selection ran **381 fewer
cases (10.6%)** than class records. JSON-java and Jackson Kotlin had identical
XML inventories in the two modes. On the jsoup clone edit, five classes split.
`ElementTest` contains parameterized tests, so its ordinary and parameterized
failures all ran together.

For the last two rows, I checked out each jsoup fix, primed both modes in
separate checkouts, then reversed only `git diff HEAD^ HEAD -- src/main/java`.
The tests stayed at the fixed revision. I compared both selected runs to a
fresh `--full` run with the defect. `NodeTest` retained both self-insertion
errors while skipping 39 siblings. `AttributesTest` retained four failures
while skipping 25 siblings. The fifth failure was in `HtmlParserTest`, which
ran as a whole.

For timing, I used separate checkouts for each mode, saved `.sieve/` after
the initial passing build, and restored those passing records before repeating
the edit. Otherwise the previous failure would force a whole-class retry.
Three pairs alternate which mode runs first. Times include the entire
`sieve run --records [--with test-methods] --executable mvn -- test -o -q`
command, excluding the initial passing build and restoration of the records.

| Edit | Class records (s) | Method records (s) | Median change |
| --- | --- | --- | ---: |
| Commons CLI | 4.099, 4.163, 4.133 | 4.167, 4.156, 4.139 | +0.023 s |
| jsoup clone | 5.172, 5.138, 5.145 | 4.998, 5.098, 4.959 | −0.147 s |

The smaller inventory did not guarantee shorter feedback. An earlier build
(`f90a626ae2cc`) took 0.396 s longer at the median on the jsoup edit. The
revised version skips method-hit deserialization during file-only scans and
avoids collecting individual hits for mixed classes. These are small local
samples; keep the option off by default and measure it on the target suite.

## Reproduction

For the history comparison, start at `5d39c6f0b75cd16f9ce780445d7966836cd54b5e`
for JSON-java or `d90d57521d931db7bf7ee464a4c0a1a9293db088` for jsoup. List
commits with `git log --first-parent --format=%H -20 HEAD -- src/main/java`
and process oldest first. Use the pilot `impact.json` as a locally excluded
file. For parents not covered by an earlier passing run, check out the parent
and prime with `--full` instead of `--base HEAD^`. At each commit run:

```sh
sieve run --executable mvn --base HEAD^ --observe --method-cache "$study/cache" \
  --output "$study/$(git rev-parse HEAD).json" --task clean --task test -- -o -q
```

Use a separate external `study=$(mktemp -d)` per project, with dependencies
already available. Preserve each run's XML before the next clean. For the
failure checks use `git diff HEAD^ HEAD -- src/main/java | git apply -R` in
a disposable checkout, change the base to `HEAD` and compare the observation
with a second run omitting `--observe --method-cache "$study/cache"`.
The history passes used release builds with SHA-256 prefixes `1052509b9e26`
and `f8a2fee295e4`. The final timing comparison used `1052509b9e26` and
`9d13e16d3885`; the latter also includes the Kotlin inline and inventory
guards. Both URI observations used `9d13e16d3885`.

For the earlier local comparisons, use the [original revisions, tasks and edits](jvm-project-pilot-2026-12-16.json)
and [follow-up binary digest](jvm-project-pilot-2026-12-16-followup.json).
The local-mode runs used fresh clones of the configured pilot commits, Temurin
17, and the same command before and after each edit:

```sh
sieve run --records --executable mvn -- test -o -q
# Jackson Kotlin: append -Dkotlin.compiler.incremental=true to both runs.
# Joda-Time: append -Dmaven.compiler.source=8 -Dmaven.compiler.target=8.
sieve run --records --executable gradle -- test --offline --no-build-cache --max-workers=3
```

Compare non-skipped XML cases by report directory, class, name and outcome,
retaining multiplicities. The main table covers one defect per project;
the additional jsoup and Petclinic controls are separate experiments. These
results do not establish general safety or performance.
