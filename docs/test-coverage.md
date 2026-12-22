# Sieve test coverage plan

This checklist covers the current Java and Kotlin/JVM module selector, its Maven
and Gradle adapters, and the evidence needed to claim faster CI. Coverage inventory:
2026-09-21. Expectations describe what a check must establish, not a claim that
every case already passes.

Add a fixture when it exercises a different dependency edge, input location, build
behavior, or failure mode. Java syntax features alone do not change this selector:
it selects whole modules and their transitive dependents.

## Priorities and status

- **P0:** Required to trust selection, failure propagation, or installation.
- **P1:** Required to evaluate real CI savings and common consumer builds.
- **P2:** Extend when a consumer needs the named feature or environment.
- **Existing:** A focused automated case exists; this does not certify its latest run.
- **Implemented:** Added in this change; actual execution evidence and environment
  limits are recorded in `VALIDATION.md`.
- **Partial:** Some relevant checks exist, but the stated acceptance is incomplete.
- **Missing:** No focused automated check was found.

Use the existing Rust tests for selection and Git cases, the fixture verifier for
native execution, and the existing workflows for CI checks. A new test framework
is unnecessary. Maven and Gradle fixtures must stay equivalent where both tools
support the case.

## Acceptance rules for every mutation

1. Start full and selective execution from equivalent isolated workspaces at the
   same revision. A passing baseline must execute its complete test inventory.
2. Define changed inputs, dependency edges, required tests, expected failing
   classes, and expected selection mode before invoking the selector.
3. The full run must observe the declared failures. The selective run must include
   every required test and observe those failures too. A compilation failure is
   a build failure, not successful detection of an expected assertion failure.
4. Check native XML reports: executed classes, invocation counts, failures, errors,
   and skipped cases. Do not accept successful exit status with missing tests.
5. Assert exact selected modules when module selection is the contract. Extra
   classes within those modules are expected. Keep optional class-level precision
   checks separate from correctness checks.
6. `ALL` runs the full suite; `NONE` starts no build and leaves no test
   reports under the current runner contract. Ordinary build commands must continue to run all tests.
7. Production `sieve run` must fail on test/build failure. Failure-ignore flags
   belong only to deliberate mutation verification so all modules can finish.

Keep the oracle independent in [scenarios.json](../scenarios.json). Never derive
the required test set or expected failures from Sieve's selection. New fixtures
use the generic native report collector, which finds module reports at any depth; do not weaken
its assertions to accommodate them.

## 1. Preserve the existing application mutations

All 21 mutations below have fixture definitions. Their native full and
selective checks must run for both build tools. `pricing + checkout` means tests
in both modules; it does not mean only classes directly calling the changed code.

| Case | Priority | Expected selection and behavior |
| --- | --- | --- |
| `tax-transitive` | P0 | Pricing + checkout; catch all seven declared failing classes after a tax change. |
| `calculator` | P0 | Pricing + checkout; catch all six declared failing classes after a shared calculation change. |
| `unrelated` | P0 | Pricing + checkout; currency failure is detected and runtime tests are excluded. |
| `unused` | P0 | Pricing + checkout even though no test fails; record conservative extra execution. |
| `gateway-implementation` | P0 | Checkout; interface implementation changes reach the declared consumer tests. |
| `inherited-fixture` | P0 | Checkout; changes to a shared test superclass rerun its module. |
| `changed-test` | P0 | Pricing; a changed test is included and its deliberate failure is observed. No module uses pricing's tests, so checkout is not selected. |
| `new-test` | P0 | Pricing; the added class executes even though it was absent from the baseline inventory. |
| `reflection` | P0 | Runtime; a reflectively reached implementation failure is observed. |
| `async` | P0 | Runtime; a failure from code running on a worker thread is observed. |
| `spring-bean` | P0 | Runtime; both injection and ServiceLoader failures are observed. |
| `spring-wiring` | P0 | Runtime; changing the configured bean reaches the integration test. |
| `resource` | P0 | Runtime; a classpath resource mutation reaches its consuming test. |
| `service-provider` | P0 | Runtime; changing the service registration reaches its consuming test. |
| `delete-class` | P0 | Checkout; deletion plus the compilable consumer edit produces the declared failure. This does not prove isolated deletion handling. |
| `delete-test` | P0 | Delete ReceiptTest alone; checkout selects three remaining classes / four invocations. |
| `docs-only` | P0 | `NONE`; native execution produces no test reports after cleanup. |
| `dependency-change` | P0 | Maven: runtime, the only module whose effective dependencies change (`dependencies_changed`); Gradle: `ALL`. The manifest's required tests are runtime's. |
| `kotlin-source` | P0 | Pricing + checkout; the Kotlin production change is detected. |
| `java-record` | P1 | Pricing + checkout; the record factory's contract failure is observed. |
| `kotlin-sealed` | P1 | Pricing + checkout; the sealed result formatter's failure is observed. |

Current counts, for detecting inventory drift:

| Execution | Classes | Invocations |
| --- | ---: | ---: |
| Baseline full suite | 15 | 17 |
| Pricing + checkout | 10 | 12 |
| Checkout only | 4 | 5 |
| Runtime only | 5 | 5 |
| `new-test`, full suite | 16 | 18 |
| `new-test`, selected | 7 | 8 |
| `delete-test`, full suite | 14 | 16 |
| `delete-test`, selected | 3 | 4 |

Update every affected inventory assertion when adding tests. In particular,
`installs_build_adapters` must agree with the tax scenario: 12 invocations and
seven failing classes. An ignored integration test is not exercised by the default
`cargo test` command.

## 2. Git changes and input classification

Evidence: [CLI tests](../tests/cli.rs) and [selection implementation](../src/main.rs).
Use temporary Git repositories; most of these cases need no JVM build.

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| GIT-01 | P0 | Clean tree against `HEAD` selects `NONE`; committed, staged, unstaged, and untracked source edits select their owners and dependents. | Implemented; see evidence below |
| GIT-02 | P0 | Several changed files and modules produce the union of affected modules without duplicates; a commit fully reverted relative to the base selects `NONE`. | Implemented; see evidence below |
| GIT-03 | P0 | Rename within a module or move across modules; include both old and new owners and their dependents, for staged and committed moves. | Implemented; see evidence below |
| GIT-04 | P0 | Delete production code, a test, or a resource without another edit selecting the same module. Select the old owner; distinguish an expected test failure from a compilation failure. | Implemented; see evidence below |
| GIT-05 | P0 | A diverged target branch uses the merge base; a synthetic PR merge checkout compared with the PR base selects the correct changes. | Implemented; see evidence below |
| GIT-06 | P0 | Unknown base, unrelated histories, genuinely shallow history, and unavailable Git each select `ALL` with a useful reason. Invalid project configuration still fails. | Implemented; see evidence below |
| GIT-07 | P0 | Root build files, module build files, wrappers, lockfiles, `impact.json`, CI scripts, and unknown tracked/untracked inputs select `ALL`. | Implemented; see evidence below |
| GIT-08 | P0 | Paths matching `ignore` globs (default: Markdown and AsciiDoc outside module sources, and `docs/**`) select `NONE`; similarly named files under module `src/` select that module. Mixed docs and source edits retain source selection. | Implemented; see evidence below |
| GIT-09 | P0 | A workspace below the Git root still notices shared and sibling repository changes and selects `ALL`; recognized repository docs retain their exemption. | Implemented; see evidence below |
| GIT-10 | P1 | Spaces, Unicode, and newlines in source filenames survive Git's NUL-delimited output; an undecodable filename causes a full fallback. Workspace paths with spaces work. | Implemented; see evidence below |
| GIT-11 | P0 | Ignored build outputs and reports outside the repository do not change selection on a repeat run; an unignored output file selects `ALL` with a diagnostic. | Implemented; see evidence below |
| GIT-12 | P0 | A submodule update selects `ALL` even when `.gitmodules` sets `ignore = all` or Git configuration ignores submodules. | Implemented: `ignored_submodules_still_count_as_changes` |
| GIT-13 | P0 | Default ignore patterns never hide module sources, such as a module named `docs`; explicit patterns still apply inside modules. | Implemented: unit check in `conservative_selection_and_build_filters` |

## 3. Dependency graphs and module ownership

Use flat module directories for these cases so graph tests stay within the current
layout contract. Discover edges through `init` as well as testing the selector with
explicit graphs; a correct traversal cannot compensate for missing discovered edges.

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| DEP-01 | P0 | Single module, two independent modules, and a direct consumer. Select only the changed owner and dependents; a consumer-only edit does not select its provider's tests. | Implemented; see evidence below |
| DEP-02 | P0 | A three-hop chain and a diamond. Include every transitive dependent once, exclude unrelated modules, and avoid depending on map iteration order. | Implemented; see evidence below |
| DEP-03 | P0 | Runtime-only project dependency: change a provider reached through reflection or ServiceLoader in another module; discover the edge and execute the consumer's failing test. | Implemented; see evidence below |
| DEP-04 | P0 | Resource-only dependency between modules: change provider configuration, service registration, or a template; include the consuming module even without a Java import. | Implemented; see evidence below |
| DEP-05 | P0 | Test-only dependency or shared test fixtures: change the provider, then independently change only the consumer. Select required tests and still produce prerequisite test artifacts after `clean`. | Implemented; see evidence below |
| DEP-06 | P0 | Add or remove a module/dependency: the build/configuration edit selects `ALL`; after updating and committing the graph, a subsequent source edit follows the new graph. | Implemented; see evidence below |
| DEP-07 | P0 | Leave `impact.json` stale after a dependency change, commit, then change the new provider. Required safety target: detect the mismatch and select `ALL` or fail clearly before trusting a subset. | Implemented; see evidence below |
| DEP-08 | P0 | Empty aggregator modules and a root project with its own sources/tests retain ownership and dependency edges during discovery and selection. | Implemented; see evidence below |
| DEP-09 | P1 | Duplicate edges and a cycle terminate with a stable selected set. Test traversal directly; native build-tool rejection of an invalid cycle must still fail the run. | Implemented; see evidence below |
| DEP-10 | P0 | Modules the build itself uses: a Maven sibling as a plugin, plugin dependency, annotation processor path, or unpacked artifact, or a sibling directory in the effective build configuration (a shared OpenAPI specification); a Gradle source directory inside another project. Setup records each as an edge. | Implemented: `maven_setup_follows_modules_the_build_itself_uses`, `native_gradle_setup_follows_shared_source_directories` |

Class-level selection must find every test that can reach a change through paths other than
bytecode references. Evidence: [class analysis](../src/classes.rs) unit tests, including
`compiled_projects_reveal_indirect_references`, which compiles its sources with `javac`.

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| CLS-01 | P0 | Class names inside strings: `@MethodSource("a.B#m")`, `@EnabledIf`, SpEL `T(a.B)`, `a.B.method` references. | Implemented |
| CLS-02 | P0 | A compile-time constant computed from a changed constant, copied onward by javac before JDK 21 or kotlinc without a reference. | Implemented |
| CLS-03 | P0 | Tests that scan for classes (ArchUnit, Spring Modulith, JUnit package suites, Cucumber, class-path scanners) run on any change. | Implemented |
| CLS-04 | P0 | A class named in a resource (logging, XML beans, service files of library types) keeps the module selection when it reaches a change; logger names and project service files do not; Spring factory and import files make the class a component of every context. | Implemented |
| CLS-05 | P1 | A source whose directory differs from its declared package maps to its classes, and never to a same-named file of another package. | Implemented |
| CLS-06 | P1 | Each selected test's `reasons` entry traces the path to the change. | Implemented |

DEP-07 now uses a committed fingerprint of conventional workspace build inputs.
A missing fingerprint selects `ALL`. A stale one makes a module selection rediscover the
graph: it stands only when `impact.json` still declares every module, edge, and shared test
module the build reports, and selects `ALL` otherwise; `refresh` rediscovers and stamps the graph.
Keep graph review explicit for external inputs and changed CI profiles/environment. Arbitrary undeclared runtime dependencies
cannot be assumed detectable; supported fixtures must declare those edges.

## 4. Setup and native build adapters

Evidence: [setup](../src/setup.rs), [Gradle adapter](../src/gradle.init.gradle),
[installer tests](../tests/cli.rs), and [compatibility smoke checks](../scripts/compat-smoke.sh).

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| BUILD-01 | P0 | Install into a clean Maven and Gradle project without the sample's existing skip adapter; discover the same graph and run the selected failures through the generated setup. | Implemented; see evidence below |
| BUILD-02 | P0 | Repeat `init`, encounter an existing Maven profile, or fail build-model discovery. Refuse conflicts, preserve existing configuration, and make no edits after failed discovery. Ordinary native commands still run all tests after installation. | Implemented; see evidence below |
| BUILD-03 | P0 | Prefer an executable project wrapper over PATH; honor `--executable` for both setup and execution. Missing or non-executable commands fail clearly. | Implemented; see evidence below |
| BUILD-04 | P0 | Reject malformed/unknown configuration fields, missing module directories, unknown dependency names, invalid module paths, ambiguous build-tool detection, and duplicate Maven coordinates. Never silently report `NONE`. | Implemented; see evidence below |
| BUILD-05 | P0 | Accept nested modules whose directories match their place in the build (`native_nested_modules_build_by_directory`); reject other custom layouts, application composites, Android, Kotlin Multiplatform, and Gradle below the supported minimum during automatic setup, with actionable errors and no generated setup. | Implemented layouts/plugin-ID rejection; below-minimum Gradle runtime not locally exercised |
| BUILD-06 | P0 | Maven parent inheritance, properties, and active profiles produce the correct module graph in the CI environment. Execution receives the applicable profile/property flags; selected tests and unrelated POM configuration are preserved. | Implemented; see evidence below |
| BUILD-07 | P0 | Maven Surefire and Failsafe honor per-module skipping, including inherited/plugin-specific configuration. Skipping provider tests must not remove artifacts needed by selected consumers. | Implemented; see evidence below |
| BUILD-08 | P0 | Gradle Groovy and Kotlin DSL: single package, direct child modules, and custom `Test` tasks connected to `check`. Every selected test task runs and every excluded test task skips. | Implemented; see evidence below |
| BUILD-09 | P0 | Java-only, Kotlin-only, and mixed sources preserve Java-to-Kotlin and Kotlin-to-Java test reachability at module boundaries. Include test resources. | Implemented; native mixed-language consumer regression |
| BUILD-10 | P1 | Forward applicable native arguments after `--` intact. Coverage, packaging, and custom tasks required by a consumer's existing job still execute; validate behavior when selection is `NONE` and those outputs would be absent. | Implemented explicit `--task`; native packaging/custom suite/report regression in `tests/native_tasks.rs` |
| BUILD-11 | P0 | Exercise the declared JDK/Maven/Gradle/Kotlin compatibility combinations with actual `init` and selected execution. Cover both branches of the Gradle project-dependency API adapter. Keep Java 8/11 smoke fixtures separate from Java 17 sample features. | Existing matrix; each run still needs verification |
| BUILD-12 | P2 | A consumer using JUnit 4, JUnit 5/6, Spock, Kotest, TestNG, parameterized/dynamic tests, or nonstandard suite names retains native test discovery and accurate report accounting. | Partial: existing JUnit 4/5 cases plus native JUnit 6 nested/dynamic, Spock, Kotest, and both TestNG provider paths in `tests/compatibility_modes.rs`; class selection, record precision, failure retention, and legacy inactive fallback verified. Arbitrary suite-name accounting remains consumer work. |

Non-`Test` Gradle tasks that launch tests, custom generated-source layouts, and
external dependency substitution need an explicit support decision before adding
positive support claims. Test conservative fallback for recognized build-input
changes; do not imply semantic discovery of these relationships already exists.

## 5. Failures, reports, and the validation oracle

Evidence: [runner](../src/main.rs), [CLI tests](../tests/cli.rs), and
[oracle/report parser](../src/fixtures.rs).

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| RUN-01 | P0 | Passing selected/full builds return success; real unit and integration failures return nonzero. Preserve the selection JSON before launching the build, including failure paths. | Implemented; see evidence below |
| RUN-02 | P0 | Compilation errors, dependency-resolution failures, missing JDK/build tools, and interrupted builds cannot appear as a passing selected run or a successful mutation. | Implemented; see evidence below |
| RUN-03 | P0 | Seed stale XML reports, then execute a smaller subset or `NONE`. Old results disappear, and the reported inventory contains only this execution. | Implemented; see evidence below |
| RUN-04 | P0 | Missing, empty, truncated, and malformed reports fail verification when tests are expected. Skips, errors, multiple methods, and parameterized invocations are accounted for independently of class count. | Implemented; see evidence below |
| RUN-05 | P0 | Inject an omitted affected test, an unexpected extra executed test, a wrong failure set, and wrong invocation counts. The verifier must reject each even when the build exits zero. | Implemented; see evidence below |
| RUN-06 | P0 | `--full` and omitted `--base` run all tests; contradictory flags, unknown options, and missing option values fail clearly. A base resembling an option is treated only as a revision. | Implemented; see evidence below |
| RUN-07 | P0 | `select` does not launch a build. An unwritable selection destination causes a visible error before execution; saved selection matches the actual native filtering arguments. | Implemented; see evidence below |
| RUN-08 | P0 | Fixture preparation refuses an existing destination; mutations refuse stacking, path traversal, symlink escapes, and unmatched replacement text without partial mutation. | Implemented; see evidence below |

For new or deleted tests, the post-mutation inventory remains independent of selector
output: `required` adds tests, `removed_tests` removes them, and `invocations` records
per-class invocation counts. The `delete-test` case exercises removal directly.

## 6. Testcontainers and service integration

The current Kafka and Redis smoke jobs establish service connectivity. They run
Maven directly from [projects/containers](../projects/containers/pom.xml), so they
remain intact. The new `selected_containers_start_only_for_affected_modules` check
adds a provider/service/independent graph and records actual startup attempts and
container IDs. It runs separately for Kafka and Redis in those jobs; local Docker
is unavailable, so those new executions still require CI confirmation.

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| INT-01 | P1 | Baseline Kafka produce/consume and Redis SET/GET succeed using mapped ports, bounded waits, and cleanup on success/failure. | Existing standalone tests |
| INT-02 | P0 | Put a service-backed consumer in a supported module graph. Change a declared provider and assert the consumer's Testcontainers tests are selected and its deliberate failure is detected. | Implemented in Docker CI; local execution unavailable |
| INT-03 | P1 | Change an independent module. Exclude the service module, execute its selected peers, and prove that no Kafka/Redis container starts. Empty test XML alone is insufficient evidence of avoided startup. | Implemented in Docker CI; local execution unavailable |
| INT-04 | P0 | Change service configuration under module resources versus container image/version configuration in a build file. Select the owning module/dependents in the first case and `ALL` in the second. | Implemented in Docker CI; local execution unavailable |
| INT-05 | P0 | Docker unavailable, image pull failure, service startup timeout, or a failing assertion returns failure with usable logs and cleans up created containers. Distinguish infrastructure failure from a fixture's expected assertion failure. | Implemented image-pull/timeout/assertion failure and cleanup; requires Docker execution |
| INT-06 | P1 | Parallel service test jobs and repeated runs do not share ports, topics, keys, or stale state that can change the selection verdict. | Implemented in Docker CI; local execution unavailable |

Start with the existing Kafka and Redis fixtures. Add databases or other services
only when they expose a different selection/setup issue or a real consumer needs them.

## 7. GitHub Actions behavior

Evidence: [main workflow](../.github/workflows/ci.yml),
[test workflow](../.github/workflows/java-tests.yml), and [integration rules](../AGENTS.md).
Existing workflow branches count as implementation, not focused regression tests.

| ID | Priority | Case and acceptance | Status |
| --- | --- | --- | --- |
| CI-01 | P0 | A pull request retains the default merge checkout, uses the PR base SHA, and fetches enough history. Verify selection using a real or locally constructed merge commit. | Implemented; see evidence below |
| CI-02 | P0 | Push selection uses the previous commit when available. Empty/all-zero push SHAs, manual runs, and other events default to full execution. Missing history also falls back to full execution. | Implemented; see evidence below |
| CI-03 | P0 | Selection `ALL`, `MODULES`, and `NONE` each reach the intended job path. If this repo defers `ALL` to a separate full stage, prove that stage runs; a consumer job without that stage must execute `ALL` itself. | Implemented; see evidence below |
| CI-04 | P0 | Failed selected execution leaves the job failed, preserves available selection/native reports, and still permits required full validation unless cancelled. Missing optional reports do not mask the original error. | Implemented; see evidence below |
| CI-05 | P0 | Quote event values via environment variables and arrays; filenames/revisions containing shell punctuation cannot become commands. Run PR code under `pull_request`, with appropriate permissions and checkout credentials. | Implemented; see evidence below |
| CI-06 | P0 | A generated report does not become an untracked selector input. A real `MODULES` scenario reaches native execution even when a repository-wide edit makes the ordinary selected job defer `ALL`. | Implemented; see evidence below |
| CI-07 | P1 | Every intended scenario appears in the executed job inventory; matrix grouping has no missing or duplicated scenario coverage. Report job count, aggregate runner time, and final workflow duration when expanding the matrix. | Implemented; see evidence below |

Run `actionlint` when editing workflows. Keep full-suite validation during rollout;
adding these cases does not require changing required checks or branch protection.

## 8. Performance cases and measurement

These are P1. The repeatable `fixtures benchmark` runner now compares native,
Sieve full, and selected runs with an independent correctness check on every sample.
See [measurements](performance.md). Current local measurements cover this small
repository with warm dependencies; they do not establish every workload below.

| ID | Workload | Required evidence |
| --- | --- | --- |
| PERF-01 | Many independent modules with a localized source change | Less total time when most expensive tests are excluded; record selected modules and actual executed tests. |
| PERF-02 | Shared core module with many dependents; several modules changed together | Measure the small or absent saving as selection approaches the full suite. |
| PERF-03 | A large single module with many tests | Record that source changes still run its entire suite; quantify selector/setup overhead. |
| PERF-04 | Documentation-only change, no change, and build/configuration change | Measure `NONE` including native `clean` startup, and measure `ALL` including selection overhead. |
| PERF-05 | Excluded Kafka/Redis module versus an affected service consumer | Count service/container starts and include startup, image handling, shutdown, and tests in total time. |
| PERF-06 | Compilation-dominated build versus test-dominated build | Separate compile/package/analysis time from test time. Show the work remaining in excluded modules. |
| PERF-07 | Cold dependencies/images, warm dependency caches, and enabled native task-output caching | Treat these as separate conditions. Compare equivalent native tasks and equivalent cache states; account for forced `clean`. |
| PERF-08 | Fresh runner versus cached Sieve executable; consumer job versus this repo's validation workflow | Include checkout/history fetch, Rust/tool installation, Sieve build, native build, reports, and any subsequent full-suite stage. Report time to selected feedback separately from final CI completion. |
| PERF-09 | Representative real repository changes | Replay source, test, docs, dependency, and shared-input changes. Measure frequency of `ALL`, weighted time savings, and any missed failures. Do not extrapolate from the toy suite alone. |

Use the existing native full build as the baseline. Also time `sieve run --full`
to isolate runner overhead from the benefit of selection. Compare identical build
goals, profiles, test inventory, JDK/tool versions, runner resources, and commit.
If Sieve adds lifecycle work to the original command, report that cost explicitly.

For a warm-cache comparison, warm each condition and measure at least five paired
runs, alternating order. Preserve raw elapsed times and report median and range.
Measure cold runs separately. Do not run competing builds concurrently on the
measurement machine. Tiny changes within timing noise are inconclusive.

Store commit/base SHAs, commands, environment/cache state, selection mode/reason,
selected modules, executed tests, observed failures, container starts, and elapsed
times with the result. Report both wall-clock duration and aggregate runner time
for parallel CI. No speed percentage should be inferred from test counts alone.

## Implementation evidence and remaining limits

- `tests/safety.rs`: GIT-01..11, BUILD-03/04, RUN-06/07, fingerprint fallback.
  Undecodable filename creation runs on Linux; macOS rejects that filename.
- `tests/setup.rs` and setup unit tests: invalid models/configuration, wrappers,
  forwarded build flags, preservation, add/remove modules and graph refresh.
- `tests/native.rs`: real Maven/Gradle deep graph, diamond, runtime reflection,
  resources, test artifacts, root tests, native failures, cycles, clean reports,
  active default profiles, custom Gradle Test task, and stale graph refresh, now
  through scoped `-pl … -am` / `:module:check` builds with stale reports of unbuilt
  modules removed. Single-module class-level runs (Maven/Gradle), a Maven site
  document both outside and inside the test resource roots, and Gradle
  configuration-cache runs for module-level and multi-module class-level selection.
- `fixtures verify --selected --class-level`: every mutation on the multi-module
  fixtures with bytecode selection; required tests, expected failures, and the exact
  executed inventory are checked by the independent oracle.
- `src/classes.rs` unit tests: supertype dispatch without sibling implementations,
  direct `super` calls alongside virtual calls to the same method, decorators,
  constant users found by source names, DI components reaching context
  tests through composed annotations and inherited configuration, reached JUnit 3
  suite aggregators, and module-local Maven documentation detection.
  Unsupported layout checks exercise real Gradle with local placeholder plugin IDs;
  they do not build Android/KMP applications.
- `tests/oracle.rs`: complete-verifier negative cases, atomic safe mutations,
  benchmark sample accounting and correctness gate.
- `tests/native_tasks.rs`: a Maven case checks Surefire 3.0.0-M5 keeps native
  exclusions and fails on a selected defect.
  An explicit-construction case on both builds compares full and selected XML:
  the factory's callback still fails while an unrelated callback is skipped.
- `tests/replay.rs`: a different failing sibling or an error replacing an
  assertion failure cannot validate a JVM selection. `src/replay.rs` checks
  source-edit medians, slowdowns and exclusions for unusable timing pairs.
- `tests/records.rs` (`test_methods`, ignored): Maven and Gradle XML verifies
  individual Jupiter methods, retained sibling evidence, failure retries, the
  no-build shortcut and shared setup. Maven also exercises incomplete records,
  parameterized siblings, class setup and worker-thread calls.
- `tests/agent_parallel.rs`: the Spring probe records an interface-only method
  and a concrete implementation without discarding either invocation. Project
  hits on worker threads stay in the aggregate record and prevent method splits.
- `tests/workflows.rs`: executes the workflow's actual event-selection shell,
  quoting/failure paths, scenario scheduling completeness, parallel job cost sums.
- `tests/cli.rs` and compatibility workflow retain JVM/Kotlin installation checks.
  The compatibility matrix still requires execution on its respective environments.
- Container startup counters and ID cleanup checks are implemented for both
  services, but require Docker. Image-pull failure and startup-timeout fault
  injection (INT-05) assert native report errors, failed status, and cleanup; these
  new checks remain unexecuted locally.
- BUILD-09 includes a native Java consumer of a Kotlin provider in a separate
  module, alongside existing Java-only and Kotlin DSL checks. BUILD-10 covers forwarded flags and native packaging, not arbitrary consumer
  coverage/analysis plugins. BUILD-12 now includes five native engine/provider cases,
  with passing baselines, irrelevant edits, and independently confirmed planted failures
  on Temurin 22.0.2/Maven 3.9.16. Runtime records are active for JUnit 6, Spock, Kotest,
  and TestNG, both through Surefire 3.6 and its own provider. Unusual suite-name accounting and other build-tool combinations remain P2.
- PERF-01..09 are workload categories, not a claim of completed measurements.
  This repository supplies localized/shared/docs fixtures and actual CI job costs.
  Many-module/large-single-module workloads, cold image/dependency caches, native
  task-cache comparisons, service timing, and representative commit-frequency
  weighting need separate datasets/runs. No general CI-speedup claim follows from
  the current small warm-cache benchmark.


## Standalone robustness samples

Four examples run without Docker or external services:

| Sample | Dependency paths and mutations |
| --- | --- |
| [Runtime plugins](../samples/runtime-plugins/README.md) | Maven runtime dependency, `ServiceLoader`, provider properties, deleted service registration, parameterized Failsafe tests, independent status code. |
| [Separate test suites](../samples/gradle-test-suites/README.md) | Gradle `java-test-fixtures`, a separate integration-test source set and resource, transitive production callers, independent unit tests. |
| [Kotlin shipping](../samples/kotlin-shipping/README.md) | Maven cross-module constants, enum lookup, extension property and a line break that changes a price. |
| [Kotlin invoices](../samples/kotlin-invoices/README.md) | Gradle inline code, value formatting, sealed discounts and changed assertions. |

[The sample checks](../tests/support/sample_projects.rs) define 18 failure-producing mutations and
compare native full execution with module-level and class-level selection. Their
oracle declares exact test classes, invocation counts, failures and errors without
reading selector output to derive expectations. Builds retain failure propagation;
Gradle uses `--continue` to finish independent tasks. After each mode's last failed
build a docs-only run must clear the reports without rebuilding.

### Upstream projects (2026-12-22)

`.github/workflows/upstream-projects.yml` builds 12 open-source projects at [pinned
revisions](../fixtures/upstream/projects.json) every week. For each it undoes real bug
fixes in production code only, runs the full suite and the class-level selection, and
fails unless both report the same failing cases. Then it runs local mode: a green
`run --records`, followed by the same edit. Last, a fresh clone on this runner selects with
`run --ci`, using records that a separate job made with `run --ci --full` on another runner.
With the code of 0.7.0 on GitHub Actions ([run](https://github.com/preacherxp/sieve/actions/runs/51081978355)),
class level, local mode and CI records each caught all **32 undone fixes**. Sums over the
fixes of each project:

| Project | Adds | Cases: CI records / local / class level / full | Seconds: CI records / local / class level / full |
| --- | --- | ---: | ---: |
| datafaker-net/datafaker | parallel classes, reflection, resource data | 7,877 / 7,877 / 69,900 / 74,280 | 77 / 88 / 120 / 128 |
| HubSpot/jinjava | JUnit 4, reflection | 1,911 / 1,887 / 6,576 / 6,690 | 115 / 84 / 143 / 141 |
| PebbleTemplates/pebble | multi-module Maven, Spring | 440 / 440 / 3,390 / 3,597 | 32 / 35 / 50 / 50 |
| navikt/mock-oauth2-server | Kotlin on Gradle, HTTP servers | 394 / 393 / 1,441 / 1,494 | 74 / 68 / 120 / 125 |
| SkillPanel/jfairy | Spock | 101 / 101 / 671 / 2,101 | 17 / 19 / 20 / 23 |
| mybatis/spring | Spring wiring | 90 / 90 / 213 / 213 | 12 / 11 / 13 / 13 |
| cbeust/jcommander | TestNG on Gradle | 540 / 540 / 1,074 / 1,113 | 6 / 5 / 7 / 6 |
| apache/casbin-jcasbin | TestNG on Maven | 744 / 746 / 933 / 1,152 | 154 / 166 / 227 / 230 |
| vavr-io/vavr | parallel classes, nested tests | 41,320 / 41,320 / 70,245 / 70,296 | 212 / 259 / 271 / 270 |
| apache/commons-lang | large single module | 225,757 / 225,757 / 338,097 / 338,097 | 209 / 233 / 311 / 312 |
| networknt/json-schema-validator | parameterized tests | 28,613 / 29,556 / 33,588 / 34,116 | 50 / 58 / 59 / 60 |
| aeron-io/agrona | multi-module Gradle, parallel classes | 53,655 / 53,655 / 10,768 / 63,054 | 147 / 43 / 33 / 108 |

The seconds come from one shared runner per project, without repetition; the full and
class-level runs also clean, local mode does not. CI records build in a fresh clone, and
their seconds leave out the download of the records, at most 6.2 MB. A failing run stops at
the first broken module.

CI records skipped tests for 31 of the 32 fixes and took less time than class level for 27.
In total they ran 61% of the full suites' cases in 75% of the time; class level took 94%.
A [second run](https://github.com/preacherxp/sieve/actions/runs/51089521987) of the same code
caught all 32 again with the same share of cases, but CI records took 86% of the time. Without
agrona the two runs took 71% and 72%. In the second run the Gradle plugin portal did not serve a
plugin to mock-oauth2-server's setup, and that project passed when its jobs were repeated.

Where records save little:

- vavr and commons-lang: some of the fixes change code that most tests execute; one vavr fix
  reruns everything. Recording also slows loops over tiny methods: that rerun took 119 s in
  local mode, 92 s with CI records, which do not record, and 91 s without Sieve.
- json-schema-validator: a few classes hold most of its cases, and the fixes reach them.
- agrona: a JUnit 4 suite of 17,900 generated cases from a library runs every time, as no
  probed method shows which class it tests. Its build also downloads the Zig compiler in every
  fresh clone, which only the CI records' seconds include. Its six CI runs took 25 to 130 s,
  and in each the test JVM started about 5 s before the end.

Class level saves little where the fixes sit in code most tests reach. mybatis/spring wires
the changed class in a Spring XML file, and `java.policy` in commons-lang names test classes
in comments, so both run whole.

The unmodified baselines run with `--observe`, which must read every report. The comparison
ignores object addresses in test names and TestNG's second copy of its reports, and does not
cover test order.

### JVM suite review (2026-12-15)

- The four sample baselines plus three executions per failure give **58 builds**.
  Previously each sample also built a README edit once and a build description or
  comment three times, for **74 builds**. These counts exclude model discovery
  and no-build runs. They measure work removed, not elapsed CI time.
- [Native POM checks](../tests/native.rs) still compare real effective models.
  Only the Spring version bump and no-op comment need execution and XML checks;
  the plugin and two property decisions use `select`. The [21 shared scenarios](../scenarios.json)
  still cover both tools, including real dependency changes.
- On Maven 3.9.16 with JDK 22.0.2, two edits to passing examples produced false greens
  at `d3f8839`. The shipping edit moved `+` to the next line in a local fee calculation.
  The [listener edit](../tests/records.rs) removed `@Component`, `@Async` and
  `@EventListener` in a static class-level copy of `projects/records`.
  With unchanged tests, `--observe` showed `NONE` missing `QuoteTest` and
  `OrderFlowTest` respectively. Rechecking the same edits retained `QuoteTest`
  in `SUBSET` and `OrderFlowTest` in `MODULES`, with zero missed failures in both.
  These are fixture regressions; [TEXT-158](../fixtures/upstream/commons-text-text158/README.md)
  supplies independent upstream failure evidence in the Maven PR samples job
  and in the compatibility workflow. Its two failing classes were both retained
  normally and both missed by the deliberately broken selector.

```bash
# Fast graph, committed-fingerprint, and missing-history checks:
cargo test --locked --test native sample_graphs
# Native execution; optionally set IMPACT_TOOL=maven or IMPACT_TOOL=gradle:
cargo test --locked --test native native_sample_mutations -- --ignored --nocapture
```

The CI `samples` jobs run the native sample check for both tools. All mutations
happen in temporary copies, including workspaces with spaces. `IMPACT_MAVEN` and
`IMPACT_GRADLE` can override the build executables.

All 18 mutations passed locally on JDK 22.0.2 with Maven 3.9.16 and Gradle 9.6.1.
The native POM checks, missing-record fallback and upstream regression also passed.
This review did not measure GitHub Actions wall time.

The `gradle-test-suites` check now asserts that changing only `IndependentTest`
starts one test JVM while the integration task's audit action still runs.
The [feedback-time investigation](jvm-feedback-time-2026-12-15.md) explains
why skipping the whole task could hide a failure.
