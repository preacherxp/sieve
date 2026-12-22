---
status: accepted
---

# Attribute evidence to modules and threads

Local mode (ADR 0001, ADR 0003) observed one module, one test framework and one test class at a time. Of 682 screened open-source projects, 527 have several modules; of the 155 others, 47 test with JUnit 4 or TestNG alone, and 89 of all configure parallel tests. The first group had no local mode, the second ran every test, and in the third overlapping classes shared all their evidence: datafaker reran 74,274 of 74,280 test cases after any edit, and recording added 25 s.

Records now belong to a module and a test class. The test JVM reports its module directory, and its view of the project is the build output of that module and its dependencies in `impact.json`. JUnit 4 and TestNG are observed where Surefire and Gradle hand over the classes and where the frameworks run them. While classes overlap, evidence goes to the class whose JUnit Platform node the thread runs, and to all overlapping classes when the thread runs none.

## Considered Options

- One record store per module directory: simple, but an edit in a library would have to find and invalidate the records of its consumers in several places.
- Register a JUnit 4 `RunListener` and TestNG listener through the build: no bytecode hooks, but it edits POMs, and a listener cannot drop classes before they load.
- Inherit the owner in threads that a test starts (`InheritableThreadLocal`): more precise for new threads, wrong for pools, which keep the class that happened to create the worker.
- Follow tasks through executors (instrument `submit`): precise for the JDK's executors only, and silently wrong for every other queue.
- Run classes one after another while recording: exact, but it slows the suites that were made parallel for speed.

## Consequences

- Work on threads without a test counts for every overlapping class. Suites that do most work in pools or servers gain little.
- `ForkJoinTask.doExec` sets the owner aside: a test that waits for a fork/join task may run another test's task, and would otherwise hide it from the class that needs it.
- Spring contexts, suites, nested launchers and frameworks without per-thread hooks keep the earlier sharing within an overlapping group.
- A module dependency missing from `impact.json` shows up as a class from an unexpected module. It discards the evidence instead of leaving a stale skip possible.
- The hooks use names inside JUnit, Surefire, Gradle and TestNG. A version without them runs every test, or shares evidence, but never skips on missing evidence.
