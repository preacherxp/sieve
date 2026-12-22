mod support;
use serde_json::Value;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use support::*;

/// A copy of `projects/records` in a Git repository, run through a Maven (or Gradle) wrapper
/// that counts its starts.
struct Project {
    temp: tempfile::TempDir,
    gradle: bool,
}

impl Project {
    fn new() -> Self {
        Self::of("projects/records")
    }

    fn of(fixture: &str) -> Self {
        Self::with_tool(fixture, false)
    }

    /// A fixture with both build files, built by Gradle.
    fn gradle(fixture: &str) -> Self {
        Self::with_tool(fixture, true)
    }

    fn with_tool(fixture: &str, gradle: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        copy(&Path::new(ROOT).join(fixture), &root);
        let (variable, default) = match gradle {
            true => ("IMPACT_GRADLE", "gradle"),
            false => ("IMPACT_MAVEN", "mvn"),
        };
        let tool = std::env::var(variable).unwrap_or_else(|_| default.into());
        let wrapper = temp.path().join("tool-counting");
        executable(
            &wrapper,
            &format!(
                "#!/bin/sh\necho start >> '{}'\nexec '{tool}' \"$@\"\n",
                temp.path().join("starts").display()
            ),
        );
        if gradle {
            let config = root.join("impact.json");
            let text = fs::read_to_string(&config).unwrap();
            fs::write(&config, text.replace("\"maven\"", "\"gradle\"")).unwrap();
        }
        let project = Self { temp, gradle };
        git(root.to_str().unwrap(), &["init", "-q"]);
        commit(&project.root(), "base");
        project
    }

    fn root(&self) -> PathBuf {
        self.temp.path().join("project")
    }

    fn starts(&self) -> usize {
        fs::read_to_string(self.temp.path().join("starts"))
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command
            .args(args)
            .env("SIEVE_CACHE_DIR", self.temp.path().join("cache"));
        command
    }

    /// Runs `sieve run` and returns the exit code, the selection, and the Maven starts it took.
    fn run(&self, extra: &[&str]) -> (i32, Value, usize) {
        self.run_with(&[], extra)
    }

    fn run_with(&self, options: &[&str], extra: &[&str]) -> (i32, Value, usize) {
        self.run_in(&[], options, extra)
    }

    /// `run_with` with additional environment variables for Maven and the test JVM.
    fn run_in(
        &self,
        env: &[(&str, &str)],
        options: &[&str],
        extra: &[&str],
    ) -> (i32, Value, usize) {
        let before = self.starts();
        let selection = self.temp.path().join("selection.json");
        let _ = fs::remove_file(&selection);
        let wrapper = self.temp.path().join("tool-counting");
        let root = self.root();
        let mut args = vec![
            "run",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            wrapper.to_str().unwrap(),
            "--output",
            selection.to_str().unwrap(),
        ];
        args.extend(options);
        args.extend(["--", "-q"]);
        let offline = std::env::var_os("IMPACT_OFFLINE").is_some();
        if offline {
            args.push(if self.gradle { "--offline" } else { "-o" });
        }
        args.extend(extra);
        let output = self
            .command(&args)
            .envs(env.iter().copied())
            .output()
            .unwrap();
        let value = serde_json::from_slice(&fs::read(&selection).unwrap_or_default())
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
        // Shown only when the test fails.
        println!("{}", String::from_utf8_lossy(&output.stdout));
        eprintln!("{}", String::from_utf8_lossy(&output.stderr));
        (output.status.code().unwrap(), value, self.starts() - before)
    }

    fn refresh(&self) {
        let wrapper = self.temp.path().join("tool-counting");
        let root = self.root();
        let mut refresh = self.command(&["refresh", "--workspace", root.to_str().unwrap()]);
        refresh.args(["--executable", wrapper.to_str().unwrap()]);
        if std::env::var_os("IMPACT_OFFLINE").is_some() {
            refresh.args(["--", if self.gradle { "--offline" } else { "-o" }]);
        }
        let output = refresh.output().unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    /// Takes over what a CI cache keeps of another checkout's run.
    fn restore(&self, main: &Project) {
        for name in CACHED {
            let from = main.root().join(".sieve").join(name);
            let to = self.root().join(".sieve").join(name);
            if from.is_dir() {
                copy(&from, &to);
            } else if from.is_file() {
                fs::create_dir_all(to.parent().unwrap()).unwrap();
                fs::copy(&from, &to).unwrap();
            }
        }
    }

    fn edit(&self, path: &str, from: &str, to: &str) {
        let path = self.root().join(path);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "{from}");
        fs::write(path, text.replacen(from, to, 1)).unwrap();
    }

    /// Asserts which test classes ran (simple names), that the build passed, and that Maven
    /// started once.
    fn expect(&self, label: &str, ran: &[&str]) -> Value {
        let (code, selection, starts) = self.run(&[]);
        assert_eq!(code, 0, "{label}: {selection:#}");
        assert_eq!(starts, 1, "{label}: Maven starts");
        assert_eq!(
            names(&selection["tests"]),
            set(ran),
            "{label}: {selection:#}"
        );
        selection
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if matches!(name.to_str(), Some("target" | ".sieve")) {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &to.join(name));
        } else {
            fs::copy(entry.path(), to.join(name)).unwrap();
        }
    }
}

fn names(tests: &Value) -> BTreeSet<String> {
    tests
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| t.as_str().unwrap().rsplit('.').next().unwrap().to_owned())
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|s| s.to_string()).collect()
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_test_methods() {
    test_methods(Project::of("projects/single-maven"));
}

#[test]
#[ignore = "requires Gradle and Java 17+"]
fn gradle_test_methods() {
    let p = Project::gradle("projects/single-gradle");
    p.edit(
        "build.gradle",
        "java { toolchain { languageVersion = JavaLanguageVersion.of(17) } }",
        "",
    );
    test_methods(p);
}

fn test_methods(p: Project) {
    let options = ["--records", "--with", "test-methods"];
    let calc = "src/main/java/example/Calculator.java";
    let report = p.root().join(if p.gradle {
        "build/test-results/test/TEST-example.CalculatorTest.xml"
    } else {
        "target/surefire-reports/TEST-example.CalculatorTest.xml"
    });
    let check = |exit, expected: &[&str]| {
        let (code, selection, _) = p.run_with(&options, &[]);
        assert_eq!(code, exit, "{selection:#}");
        let xml = fs::read_to_string(&report).unwrap();
        let actual: Vec<_> = xml.lines().filter(|l| l.contains("<testcase ")).collect();
        assert_eq!(actual.len(), expected.len(), "{selection:#}\n{xml}");
        for name in expected {
            assert!(
                actual.iter().any(|l| l.contains(&format!("name=\"{name}"))),
                "{xml}"
            );
        }
        selection
    };
    let both = ["add", "subtract"];
    let full = check(0, &both);
    p.edit(calc, "a + b", "b + a");
    let partial = check(0, &["add"]);
    assert_eq!(
        names(&partial["skipped_methods"]),
        set(&["CalculatorTest#subtract"])
    );
    assert_eq!(
        partial["summary"]["cases_total"],
        full["summary"]["cases_total"]
    );
    assert_eq!(p.run_with(&options, &[]).2, 0);
    // The omitted sibling's evidence must survive a passing partial run.
    p.edit(calc, "a - b", "a + b");
    check(1, &["subtract"]);
    check(1, &both);
    p.edit(calc, "a + b", "a - b");
    check(0, &both);
    p.edit("src/test/java/example/CalculatorTest.java", "class CalculatorTest {",
        "class CalculatorTest { @org.junit.jupiter.api.BeforeEach void setup() { new Calculator().add(1, 2); }");
    check(0, &both);
    p.edit(calc, "b + a", "a + b");
    check(0, &both);
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn test_methods_keep_ambiguous_classes_together() {
    let p = Project::of("projects/single-maven");
    let options = ["--records", "--with", "test-methods"];
    write(
        &p.root(),
        "src/test/java/example/SharedTest.java",
        r#"
        package example;
        import org.junit.jupiter.api.*;
        class SharedTest {
            @BeforeAll static void setup() { new Calculator().add(1, 2); }
            @Test void first() {}
            @Test void second() {}
        }
        class MixedTest {
            @Test void first() { new Calculator().add(1, 2); }
            @Test void second() {}
            @org.junit.jupiter.params.ParameterizedTest
            @org.junit.jupiter.params.provider.ValueSource(ints = {1, 2})
            void other(int n) {}
        }
        class WorkerTest {
            @Test void first() {
                java.util.concurrent.CompletableFuture.runAsync(() -> new Calculator().add(1, 2)).join();
            }
            @Test void second() {}
        }
    "#,
    );
    let (code, full, _) = p.run_with(&options, &[]);
    assert_eq!(code, 0, "{full:#}");
    // Simulate a partial record: a missing sibling must widen the decision.
    let record = p.root().join(".sieve/records/example.CalculatorTest.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    value["cases"]
        .as_object_mut()
        .unwrap()
        .remove("subtract")
        .unwrap();
    fs::write(record, serde_json::to_vec(&value).unwrap()).unwrap();
    p.edit("src/main/java/example/Calculator.java", "a + b", "b + a");
    let (code, selected, _) = p.run_with(&options, &[]);
    assert_eq!(code, 0, "{selected:#}");
    assert!(selected["skipped_methods"].is_null(), "{selected:#}");
    for (class, count) in [
        ("SharedTest", 2),
        ("MixedTest", 4),
        ("WorkerTest", 2),
        ("CalculatorTest", 2),
    ] {
        let report = p
            .root()
            .join(format!("target/surefire-reports/TEST-example.{class}.xml"));
        assert_eq!(
            fs::read_to_string(report)
                .unwrap()
                .matches("<testcase ")
                .count(),
            count,
            "{class}"
        );
    }
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_modules_keep_their_own_records() {
    module_records(Project::of("projects/maven"));
}

#[test]
#[ignore = "requires Gradle and Java 17+"]
fn gradle_modules_keep_their_own_records() {
    module_records(gradle_modules());
}

fn gradle_modules() -> Project {
    let p = Project::gradle("projects/gradle");
    p.edit(
        "build.gradle",
        "java { toolchain { languageVersion = JavaLanguageVersion.of(17) } }",
        "",
    );
    // Kotlin may not have a target for the newest JDK yet.
    let properties = p.root().join("gradle.properties");
    let text = fs::read_to_string(&properties).unwrap();
    fs::write(
        properties,
        text + "\nkotlin.jvm.target.validation.mode=warning\n",
    )
    .unwrap();
    p
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_ci_records_start_no_test_jvm_for_unreached_modules() {
    shared_modules(|| Project::of("projects/maven"));
}

#[test]
#[ignore = "requires Gradle and Java 17+"]
fn gradle_ci_records_start_no_test_jvm_for_unreached_modules() {
    shared_modules(gradle_modules);
}

/// A checkout with restored records and no build output, as on a CI runner.
fn shared_modules(project: impl Fn() -> Project) {
    let main = project();
    main.refresh();
    let (code, full, _) = main.run_with(&["--ci", "--full"], &[]);
    assert_eq!(code, 0, "{full:#}");
    let checkout = |edit: &dyn Fn(&Project)| {
        let pull = project();
        pull.refresh();
        pull.restore(&main);
        edit(&pull);
        let (code, selection, _) = pull.run_with(&["--ci"], &[]);
        let ran: BTreeSet<String> = selection["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| t.as_str().unwrap().split(':').next().unwrap().to_owned())
            .collect();
        let quiet = selection["reason"]
            .as_str()
            .unwrap()
            .contains("no test JVM for");
        (pull, code, ran, quiet, selection)
    };
    let receipt = "checkout/src/main/java/example/LegacyReceipt.java";
    // `checkout` depends on `pricing`; `runtime` stands alone. Every test is accounted for.
    let (pull, code, ran, quiet, selection) =
        checkout(&|p| p.edit(receipt, "\"receipt\"", "\"rec\" + \"eipt\".toString()"));
    assert_eq!(code, 0, "{selection:#}");
    assert!(quiet, "{selection:#}");
    assert_eq!(ran, set(&["checkout"]), "{selection:#}");
    let listed = |s: &Value, key: &str| s[key].as_array().map_or(0, Vec::len);
    assert_eq!(
        listed(&selection, "tests") + listed(&selection, "skipped"),
        listed(&full, "tests"),
        "{selection:#}"
    );
    // A failure ends the shortcut: what the shared run saw no longer holds here.
    pull.edit(receipt, "\"eipt\"", "\"broken\"");
    let (code, red, _) = pull.run_with(&["--ci"], &[]);
    assert_eq!(code, 1, "{red:#}");
    assert!(!pull.root().join(".sieve/shared.json").exists());

    // An edit in a library starts the modules depending on it, and a failure there is found.
    let (_, code, ran, quiet, selection) = checkout(&|p| {
        p.edit(
            "pricing/src/main/java/example/TaxRules.java",
            "return 20;",
            "return 21;",
        )
    });
    assert_eq!(code, 1, "{selection:#}");
    assert!(quiet, "{selection:#}");
    // Gradle stops at the first module that fails.
    assert!(
        ran.is_subset(&set(&["pricing", "checkout"])),
        "{selection:#}"
    );

    // A build edit, and a record of a failed test, start the test JVMs again.
    let build = if main.gradle {
        "build.gradle"
    } else {
        "pom.xml"
    };
    let (_, _, _, quiet, selection) = checkout(&|p| {
        let path = p.root().join(build);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(
            &path,
            text + if p.gradle {
                "\n// edit\n"
            } else {
                "\n<!-- edit -->\n"
            },
        )
        .unwrap();
    });
    assert!(!quiet, "{selection:#}");
    let (_, code, ran, quiet, selection) = checkout(&|p| {
        let records = fs::read_dir(p.root().join(".sieve/records")).unwrap();
        for path in records.map(|e| e.unwrap().path()) {
            if path.to_str().unwrap().contains("AsyncIT") {
                let text = fs::read_to_string(&path).unwrap();
                fs::write(&path, text.replace("\"passed\": true", "\"passed\": false")).unwrap();
            }
        }
    });
    assert_eq!(code, 0, "{selection:#}");
    assert!(quiet, "{selection:#}");
    assert_eq!(ran, set(&["runtime"]), "{selection:#}");
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn unmet_assumptions_do_not_rerun_a_class_that_passed() {
    let p = Project::new();
    let class = |name: &str, passing: &str| {
        write(
            &p.root(),
            &format!("src/test/java/example/{name}.java"),
            format!(
                "package example;\nimport org.junit.jupiter.api.*;\nclass {name} {{\n\
                 @Test void assumed() {{ Assumptions.assumeTrue(new Calculator().add(1, 1) == 3); }}\n\
                 {passing} }}\n"
            ),
        );
    };
    class("MixedTest", "@Test void passes() { new Calculator(); }");
    class("AssumedTest", "");
    let (code, first, _) = p.run(&[]);
    assert_eq!(code, 0, "{first:#}");
    let formatter = "src/main/java/example/Formatter.java";
    let text = fs::read_to_string(p.root().join(formatter)).unwrap();
    let at = text.rfind("return ").unwrap();
    fs::write(
        p.root().join(formatter),
        format!("{}int unused = 1; {}", &text[..at], &text[at..]),
    )
    .unwrap();
    // A class whose every test was aborted has shown nothing yet.
    let unrelated = p.expect("unrelated edit", &["FormatterTest", "AssumedTest"]);
    assert_eq!(
        unrelated["reasons"]["example.MixedTest"],
        "Unchanged test record"
    );
    p.edit(
        "src/main/java/example/Calculator.java",
        "return a + b;",
        "int sum = a + b;\n        return sum;",
    );
    p.expect(
        "edit to what the assumption ran",
        &["AdditionTest", "AssumedTest", "MixedTest"],
    );
}

/// `checkout` depends on `pricing`; `runtime` stands alone.
fn module_records(p: Project) {
    let root = p.root();
    // The same class name in two modules, and a resource that crosses the module boundary
    // inside `pricing`'s jar.
    let same = |module: &str, call: &str| {
        write(
            &root,
            &format!("{module}/src/test/java/example/SameTest.java"),
            format!(
                "package example;\nimport org.junit.jupiter.api.Test;\n\
                 class SameTest {{ @Test void same() {{ {call} }} }}\n"
            ),
        );
    };
    same("pricing", "new CurrencyLabel().label();");
    same("checkout", "new LegacyReceipt().text();");
    write(&root, "pricing/src/main/resources/rates.txt", "one\n");
    write(
        &root,
        "checkout/src/test/java/example/RatesTest.java",
        r#"package example;
        import org.junit.jupiter.api.*;
        class RatesTest {
            @Test void rates() throws Exception {
                try (var in = TaxRules.class.getResourceAsStream("/rates.txt")) {
                    Assertions.assertEquals("one", new String(in.readAllBytes()).trim());
                }
            }
        }"#,
    );
    // Unreached modules are known only from an up-to-date module graph.
    p.refresh();
    commit(&root, "more tests");
    let reason = |selection: &Value| selection["reason"].as_str().unwrap().to_owned();
    let run = |label: &str| {
        let (code, selection, starts) = p.run_with(&["--records"], &[]);
        let tests: BTreeSet<String> = selection["tests"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| t.as_str().unwrap().replace("example.", ""))
            // Starts a context by itself, which records do not follow: runs in every build.
            .filter(|t| t != "runtime:SpringWiringIT")
            .collect();
        eprintln!("{label}: {tests:?}");
        (code, tests, starts, selection)
    };
    let check = |label: &str, expected: &[&str]| {
        let (code, tests, _, selection) = run(label);
        assert_eq!(code, 0, "{label}: {selection:#}");
        assert_eq!(tests, set(expected), "{label}: {selection:#}");
        selection
    };
    let (code, all, _, first) = run("first run");
    assert_eq!(code, 0, "{first:#}");
    for test in ["pricing:SameTest", "checkout:SameTest", "runtime:AsyncIT"] {
        assert!(all.contains(test), "{test}: {first:#}");
    }
    let total = all.len() + 1;
    assert_eq!(first["summary"]["classes_total"], total, "{first:#}");
    assert_eq!(run("no change").2, 0);

    p.edit(
        "pricing/src/main/java/example/CurrencyLabel.java",
        "\"EUR\"",
        "\"E\" + \"UR\".toString()",
    );
    let label = check(
        "used only in its own module",
        &["pricing:CurrencyLabelTest", "pricing:SameTest"],
    );
    assert_eq!(label["summary"]["classes_total"], total, "{label:#}");

    p.edit(
        "checkout/src/main/java/example/LegacyReceipt.java",
        "\"receipt\"",
        "\"rec\" + \"eipt\".toString()",
    );
    let leaf = check(
        "the other module's class of the same name",
        &["checkout:ReceiptTest", "checkout:SameTest"],
    );
    assert!(reason(&leaf).contains("no test JVM for"), "{leaf:#}");
    assert_eq!(leaf["summary"]["classes_total"], total, "{leaf:#}");

    p.edit(
        "pricing/src/main/java/example/TaxRules.java",
        "return 20;",
        "int rate = 20; return rate;",
    );
    let across = check(
        "used across modules",
        &[
            "checkout:CheckoutTest",
            "checkout:ParameterizedCheckoutTest",
            "pricing:KotlinPriceFormatterTest",
            "pricing:PriceCalculatorTest",
            "pricing:PriceOutcomeTest",
            "pricing:PriceQuoteTest",
            "pricing:TaxRulesTest",
        ],
    );
    assert!(across["reasons"]["checkout:example.CheckoutTest"]
        .as_str()
        .unwrap()
        .contains("example/TaxRules#percent()I"));

    // A dependent module's failure is found, and stays selected until it passes.
    p.edit("pricing/src/main/resources/rates.txt", "one", "two");
    let (code, tests, _, broken) = run("a resource in the dependency's jar");
    assert_ne!(code, 0, "{broken:#}");
    assert!(tests.contains("checkout:RatesTest"), "{broken:#}");
    let (code, tests, _, broken) = run("the failure repeats");
    assert_ne!(code, 0, "{broken:#}");
    assert!(tests.contains("checkout:RatesTest"), "{broken:#}");
    p.edit("pricing/src/main/resources/rates.txt", "two", "one");
    let (code, tests, _, fixed) = run("the resource is back");
    assert_eq!(code, 0, "{fixed:#}");
    assert!(tests.contains("checkout:RatesTest"), "{fixed:#}");
    assert!(!tests.contains("pricing:TaxRulesTest"), "{fixed:#}");
    // Failed tests ran on compiled classes, so nothing calls for a clean build.
    assert!(!reason(&fixed).contains("clean:"), "{fixed:#}");

    // Without the edge in `impact.json`, code from `pricing` cannot be followed.
    let config = root.join("impact.json");
    let mut value: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    value["modules"]["checkout"] = serde_json::json!([]);
    fs::write(&config, serde_json::to_vec(&value).unwrap()).unwrap();
    for label in ["missing edge", "missing edge again"] {
        p.edit(
            "checkout/src/main/java/example/LegacyReceipt.java",
            "\"rec\"",
            "\"\" + \"rec\"",
        );
        let (code, tests, _, selection) = run(label);
        assert_eq!(code, 0, "{label}: {selection:#}");
        assert!(tests.contains("checkout:CheckoutTest"), "{selection:#}");
        assert!(
            selection["reason"]
                .as_str()
                .unwrap()
                .contains("sieve refresh"),
            "{selection:#}"
        );
    }
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_junit4_classes_have_records() {
    let p = Project::of("projects/junit4");
    without_the_platform(&p, &[]);
    // Surefire feeds several forks one class at a time.
    without_the_platform(&p, &["-DforkCount=2"]);
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_junit4_classes_have_records_in_parallel() {
    let p = Project::of("projects/junit4");
    // The provider for JUnit 4.7+ builds every runner before it runs the first.
    let extra = [
        "-Dparallel=classes",
        "-DthreadCount=1",
        "-DperCoreThreadCount=false",
    ];
    without_the_platform(&p, &extra);
}

#[test]
#[ignore = "requires Gradle and Java 17+"]
fn gradle_junit4_classes_have_records() {
    without_the_platform(&Project::gradle("projects/junit4"), &[]);
}

/// Test classes that run without the JUnit Platform: observed, selected, and rerun after a
/// failure. `TableTest` uses the calculator only while its runner is built.
fn without_the_platform(p: &Project, extra: &[&str]) {
    let run = |label: &str| {
        let (code, selection, starts) = p.run_with(&["--records"], extra);
        let tests = names(&selection["tests"]);
        assert!(
            !selection["reason"]
                .as_str()
                .unwrap()
                .contains("without Sieve"),
            "{label}: {selection:#}"
        );
        (code, tests, starts, selection)
    };
    let all = set(&[
        "AdditionTest",
        "OldStyleTest",
        "SubtractionTest",
        "TableTest",
        "WordsTest",
    ]);
    let (code, tests, _, first) = run("first run");
    assert_eq!((code, tests), (0, all), "{first:#}");
    assert_eq!(run("no change").2, 0);

    let calculator = "src/main/java/example/Calculator.java";
    p.edit(calculator, "a + b", "b + a");
    let (code, tests, _, edited) = run("an edit");
    assert_eq!(
        (code, tests),
        (0, set(&["AdditionTest", "TableTest"])),
        "{edited:#}"
    );

    p.edit("src/main/java/example/Words.java", "\" \"", "\"-\"");
    let words = set(&["OldStyleTest", "WordsTest"]);
    let (code, tests, _, broken) = run("a failure");
    assert_eq!((code, tests), (1, words.clone()), "{broken:#}");
    let (code, tests, _, broken) = run("the failure repeats");
    assert_eq!((code, tests), (1, words.clone()), "{broken:#}");
    p.edit("src/main/java/example/Words.java", "\"-\"", "\" \"");
    let (code, tests, _, fixed) = run("the fix");
    assert_eq!((code, tests), (0, words), "{fixed:#}");
    p.edit(calculator, "b + a", "a + b");
    assert_eq!(run("the calculator as it was").0, 0);
}

#[test]
#[ignore = "requires Maven and Java 17+"]
fn maven_testng_classes_have_records() {
    let p = Project::of("projects/junit4");
    p.edit(
        "pom.xml",
        "<groupId>junit</groupId><artifactId>junit</artifactId><version>4.13.2</version>",
        "<groupId>org.testng</groupId><artifactId>testng</artifactId><version>7.11.0</version>",
    );
    testng(p);
}

#[test]
#[ignore = "requires Gradle and Java 17+"]
fn gradle_testng_classes_have_records() {
    let p = Project::gradle("projects/junit4");
    p.edit(
        "build.gradle",
        "'junit:junit:4.13.2' }",
        "'org.testng:testng:7.11.0' }\ntest { useTestNG(); jvmArgs = ['-Dassigned=true'] }",
    );
    testng(p);
}

fn testng(p: Project) {
    let root = p.root();
    fs::remove_dir_all(root.join("src/test")).unwrap();
    let class = |name: &str, body: &str| {
        write(
            &root,
            &format!("src/test/java/example/{name}.java"),
            format!(
                "package example;\nimport static org.testng.Assert.assertEquals;\n\
                 import org.testng.annotations.*;\npublic class {name} {{\n{body}\n}}\n"
            ),
        );
    };
    class(
        "AdditionTest",
        "@Test public void adds() { assertEquals(new Calculator().add(1, 2), 3); }",
    );
    class(
        "SubtractionTest",
        "private int result;\n\
         @BeforeClass public void prepare() { result = new Calculator().subtract(3, 2); }\n\
         @Test public void subtracts() { assertEquals(result, 1); }",
    );
    class(
        "WordsTest",
        "@DataProvider public Object[][] words() { return new Object[][] {{Words.join(\"a\", \"b\")}}; }\n\
         @Test(dataProvider = \"words\") public void joins(String joined) { assertEquals(joined, \"a b\"); }",
    );
    // Dropping it would take the preparation from the classes that rely on it.
    class(
        "SuiteTest",
        "static boolean ready;\n@BeforeSuite public void prepare() { ready = true; }\n\
         @Test public void runs() {}",
    );
    class(
        "ReadyTest",
        "@Test public void ready() { assertEquals(SuiteTest.ready, true); }",
    );
    commit(&root, "TestNG");
    let check = |label: &str, exit: i32, expected: &[&str]| {
        let (code, selection, _) = p.run_with(&["--records"], &[]);
        assert_eq!(code, exit, "{label}: {selection:#}");
        assert_eq!(
            names(&selection["tests"]),
            set(expected),
            "{label}: {selection:#}"
        );
        assert!(
            !selection["reason"]
                .as_str()
                .unwrap()
                .contains("without Sieve"),
            "{label}: {selection:#}"
        );
    };
    check(
        "first run",
        0,
        &[
            "AdditionTest",
            "ReadyTest",
            "SubtractionTest",
            "SuiteTest",
            "WordsTest",
        ],
    );
    p.edit("src/main/java/example/Calculator.java", "a + b", "b + a");
    check("an edit", 0, &["AdditionTest", "SuiteTest"]);
    p.edit("src/main/java/example/Words.java", "\" \"", "\"-\"");
    check("a failure", 1, &["SuiteTest", "WordsTest"]);
    check("the failure repeats", 1, &["SuiteTest", "WordsTest"]);
    p.edit("src/main/java/example/Words.java", "\"-\"", "\" \"");
    check("the fix", 0, &["SuiteTest", "WordsTest"]);
}

const ALL: &[&str] = &[
    "AdditionTest",
    "ComposedGreetingTest",
    "DefaultsFirstTest",
    "DefaultsSecondTest",
    "FormatterTest",
    "GreeterTest",
    "GreetingControllerTest",
    "GreetingTest",
    "HierarchyTest",
    "LimitsTest",
    "MultiplicationTest",
    "OrderFlowTest",
    "PriceTest",
    "PropertySourceFirstTest",
    "PropertySourceSecondTest",
    "ShapeTest",
];

/// Full-context tests that load the application's configuration and services.
const BOOT: &[&str] = &[
    "ComposedGreetingTest",
    "GreetingTest",
    "OrderFlowTest",
    "PropertySourceFirstTest",
    "PropertySourceSecondTest",
];

/// Full-context tests that call the greeting service. Its constructor only stores the
/// configured prefix, so the other context tests do not depend on it.
const GREETING: &[&str] = &[
    "ComposedGreetingTest",
    "GreetingTest",
    "PropertySourceFirstTest",
    "PropertySourceSecondTest",
];

fn with(names: &[&str], more: &[&'static str]) -> Vec<&'static str> {
    let mut all: Vec<&'static str> = names
        .iter()
        .map(|n| *ALL.iter().chain(more).find(|a| *a == n).unwrap())
        .collect();
    all.extend(more);
    all
}

#[test]
#[cfg(feature = "agent")]
fn native_tests_without_listener_events_remain_active_and_report_why() {
    let p = Project::of("projects/single-maven");
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true}"#,
    );
    executable(
        &p.temp.path().join("tool-counting"),
        &format!(
            r#"#!/bin/sh
echo start >> '{}'
mkdir -p target/surefire-reports
cat > target/surefire-reports/TEST-example.NativeTest.xml <<'REPORT'
<testsuite name="example.NativeTest" tests="1" failures="0" errors="0" skipped="0" time="0.1"><testcase classname="example.NativeTest" name="works" time="0.1"/></testsuite>
REPORT
"#,
            p.temp.path().join("starts").display()
        ),
    );
    for _ in 0..2 {
        let (code, selection, starts) = p.run(&[]);
        assert_eq!((code, starts), (0, 1), "{selection:#}");
        assert_eq!(selection["mode"], "ALL");
        assert_eq!(names(&selection["tests"]), set(&["NativeTest"]));
        let reason = selection["reason"].as_str().unwrap();
        assert!(
            reason.contains("without Sieve execution-listener events"),
            "{reason}"
        );
        assert!(reason.contains("Java 17+"), "{reason}");
    }
    // Even listener events do not validate a run whose probes failed.
    let wrapper = p.temp.path().join("tool-counting");
    let script = fs::read_to_string(&wrapper).unwrap();
    executable(
        &wrapper,
        &format!(
            r#"{script}
cat > .sieve/run/summary-1234-untrusted.json <<'SUMMARY'
{{"ran":["example.NativeTest"],"dropped":[],"notes":["Agent error, no records kept: failed probe"],"reliable":false}}
SUMMARY
"#
        ),
    );
    for _ in 0..2 {
        let (code, selection, starts) = p.run(&[]);
        assert_eq!((code, starts), (0, 1), "{selection:#}");
        assert!(
            selection["reason"]
                .as_str()
                .unwrap()
                .contains("incomplete runtime evidence; no-build shortcut disabled"),
            "{selection:#}"
        );
    }
}

#[test]
#[ignore = "requires Java 17+ and Maven with the single-module fixture's dependencies"]
fn records_select_overlapping_classes_and_skip_an_independent_cohort() {
    let p = Project::of("projects/single-maven");
    fs::remove_dir_all(p.root().join("src")).unwrap();
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true}"#,
    );
    write(
        &p.root(),
        "src/main/java/example/Service.java",
        r#"
package example;
public class Service {
    public static int first() { return 1; }
    public static int second() { return 2; }
    public static int independent() { return 3; }
    public static int onlyFirst() { return 4; }
    public static int onlySecond() { return 5; }
}
"#,
    );
    write(
        &p.root(),
        "src/test/resources/junit-platform.properties",
        "junit.jupiter.execution.parallel.enabled=true\njunit.jupiter.execution.parallel.mode.default=concurrent\njunit.jupiter.execution.parallel.config.strategy=fixed\njunit.jupiter.execution.parallel.config.fixed.parallelism=2\n",
    );
    write(
        &p.root(),
        "src/test/java/example/Rendezvous.java",
        r#"
package example;
class Rendezvous {
    static final java.util.concurrent.CyclicBarrier both = new java.util.concurrent.CyclicBarrier(2);
    static void meet() throws Exception { both.await(5, java.util.concurrent.TimeUnit.SECONDS); }
}
"#,
    );
    // Each class calls one method itself and one through a pool, where the other class's
    // waiting thread may run it.
    for (name, method, value, own) in [
        ("FirstTest", "first", 1, "onlyFirst() - 3"),
        ("SecondTest", "second", 2, "onlySecond() - 3"),
    ] {
        write(
            &p.root(),
            &format!("src/test/java/example/{name}.java"),
            format!(
                r#"
package example;
class {name} {{
    @org.junit.jupiter.api.Test void checks() throws Exception {{
        Rendezvous.meet();
        int actual = java.util.concurrent.CompletableFuture.supplyAsync(Service::{method}).join();
        org.junit.jupiter.api.Assertions.assertEquals({value}, actual);
        org.junit.jupiter.api.Assertions.assertEquals({value}, Service.{own});
        // Observing a thread must not keep it, and with it its class loader, alive.
        Thread worker = new Thread(Service::{method});
        var reachable = new java.lang.ref.WeakReference<>(worker);
        worker.start();
        worker.join();
        worker = null;
        for (int i = 0; i < 50 && reachable.get() != null; i++) {{ System.gc(); Thread.sleep(20); }}
        org.junit.jupiter.api.Assertions.assertNull(reachable.get());
        Rendezvous.meet();
    }}
}}
"#
            ),
        );
    }
    write(
        &p.root(),
        "src/test/java/example/IndependentTest.java",
        r#"
package example;
@org.junit.jupiter.api.parallel.Isolated
class IndependentTest {
    @org.junit.jupiter.api.Test void checks() {
        org.junit.jupiter.api.Assertions.assertEquals(3, Service.independent());
    }
}
"#,
    );
    p.expect(
        "first parallel run",
        &["FirstTest", "SecondTest", "IndependentTest"],
    );
    for (name, own, other) in [
        ("FirstTest", "onlyFirst", "onlySecond"),
        ("SecondTest", "onlySecond", "onlyFirst"),
    ] {
        let record: Value = serde_json::from_slice(
            &fs::read(p.root().join(format!(".sieve/records/example.{name}.json"))).unwrap(),
        )
        .unwrap();
        for method in ["example/Service#first()I", "example/Service#second()I"] {
            assert!(record["methods"].get(method).is_some(), "{record:#}");
        }
        let used = |method: &str| {
            let key = format!("example/Service#{method}()I");
            record["methods"].get(key).is_some()
        };
        assert!(used(own) && !used(other), "{record:#}");
    }
    p.edit(
        "src/main/java/example/Service.java",
        "return 5;",
        "int value = 5; return value;",
    );
    // The barrier needs both classes, so this only looks at the choice.
    let (_, precise, _) = p.run(&[]);
    assert_eq!(
        names(&precise["tests"]),
        set(&["SecondTest"]),
        "{precise:#}"
    );
    p.edit(
        "src/main/java/example/Service.java",
        "return 1;",
        "int value = 1; return value;",
    );
    let selection = p.expect("changed concurrent cohort", &["FirstTest", "SecondTest"]);
    assert_eq!(
        names(&selection["skipped"]),
        set(&["IndependentTest"]),
        "{selection:#}"
    );
    p.edit(
        "src/main/java/example/Service.java",
        "return value;",
        "return value + 1;",
    );
    let (code, failed, _) = p.run(&[]);
    assert_ne!(code, 0, "{failed:#}");
    assert_eq!(
        names(&failed["tests"]),
        set(&["FirstTest", "SecondTest"]),
        "{failed:#}"
    );
}

/// The stored record of a test class in the package `example`.
fn record(p: &Project, test: &str) -> Value {
    let path = p.root().join(format!(".sieve/records/example.{test}.json"));
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

/// A subclass runs the `@Nested` tests of its base class, which JUnit reports as the base's.
#[test]
#[ignore = "requires Java 17+ and Maven with the single-module fixture's dependencies"]
fn records_tell_parallel_subclasses_with_inherited_nested_tests_apart() {
    let p = Project::of("projects/single-maven");
    fs::remove_dir_all(p.root().join("src")).unwrap();
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true}"#,
    );
    write(
        &p.root(),
        "src/test/resources/junit-platform.properties",
        "junit.jupiter.execution.parallel.enabled=true\njunit.jupiter.execution.parallel.mode.default=concurrent\n",
    );
    let class = |dir: &str, name: &str, body: &str| {
        write(
            &p.root(),
            &format!("src/{dir}/java/example/{name}.java"),
            format!("package example;\nimport org.junit.jupiter.api.*;\n{body}\n"),
        );
    };
    write(
        &p.root(),
        "src/main/java/example/Shapes.java",
        "package example;\npublic class Shapes {\n\
         public static int circle() { return 1; }\n\
         public static int square() { return 1; }\n\
         public static int line() { return 0; }\n}\n",
    );
    class(
        "test",
        "ShapeTest",
        "abstract class ShapeTest {\nabstract int value();\n\
         @Test void own() { Assertions.assertNotNull(this); }\n\
         @Nested class Inherited { @Test void positive() { Assertions.assertTrue(value() > 0); } }\n}",
    );
    let shape = |name: &str, method: &str| {
        class(
            "test",
            name,
            &format!(
                "class {name} extends ShapeTest {{ int value() {{ return Shapes.{method}(); }} }}"
            ),
        );
    };
    shape("CircleTest", "circle");
    shape("SquareTest", "square");
    p.expect("first run", &["ShapeTest", "CircleTest", "SquareTest"]);
    assert_eq!(p.run(&[]).2, 0, "no change");
    let circle = record(&p, "CircleTest");
    let circle = circle["methods"].as_object().unwrap();
    assert!(circle.contains_key("example/Shapes#circle()I"));
    assert!(!circle.contains_key("example/Shapes#square()I"));
    // A new subclass with a failing inherited test, while the base class is unchanged.
    shape("LineTest", "line");
    let (code, selection, _) = p.run(&[]);
    assert_ne!(code, 0, "{selection:#}");
    assert!(
        names(&selection["tests"]).contains("LineTest"),
        "{selection:#}"
    );
}

#[test]
#[ignore = "requires Java 17+ and Maven with the single-module fixture's dependencies"]
fn records_must_run_bypasses_unchanged_build_and_respects_native_filters() {
    let p = Project::of("projects/single-maven");
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true,"must_run":["example.*"]}"#,
    );
    let (code, first, _) = p.run(&[]);
    assert_eq!(code, 0, "{first:#}");
    assert!(!names(&first["tests"]).is_empty(), "{first:#}");
    let (code, repeated, starts) = p.run(&[]);
    assert_eq!((code, starts), (0, 1), "{repeated:#}");
    assert_eq!(
        names(&repeated["tests"]),
        names(&first["tests"]),
        "{repeated:#}"
    );
    for test in repeated["tests"].as_array().unwrap() {
        assert_eq!(
            repeated["reasons"][test.as_str().unwrap()],
            "Always run: matched must_run policy"
        );
    }
    let selected = first["tests"][0].as_str().unwrap();
    let filter = format!("-Dtest={selected}");
    let (code, explicit, _) = p.run(&["test", &filter]);
    assert_eq!(code, 0, "{explicit:#}");
    assert_eq!(
        explicit["tests"],
        serde_json::json!([selected]),
        "{explicit:#}"
    );
    assert!(explicit["reason"]
        .as_str()
        .unwrap()
        .contains("Explicit native test filter"));
}

#[test]
#[ignore = "requires Java 17+ and Maven with the single-module fixture's dependencies"]
fn records_nested_must_run_selects_the_enclosing_class() {
    let p = Project::of("projects/single-maven");
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true,"must_run":["example.PolicyTest$Inner"]}"#,
    );
    write(
        &p.root(),
        "src/test/java/example/PolicyTest.java",
        r#"
package example;
class PolicyTest {
    @org.junit.jupiter.api.Nested class Inner {
        @org.junit.jupiter.api.Test void runs() { org.junit.jupiter.api.Assertions.assertTrue(true); }
    }
}
"#,
    );
    let (code, first, _) = p.run(&[]);
    assert_eq!(code, 0, "{first:#}");
    assert!(names(&first["tests"]).contains("PolicyTest"), "{first:#}");
    let repeated = p.expect("nested always-run policy", &["PolicyTest"]);
    assert_eq!(
        repeated["reasons"]["example.PolicyTest"],
        "Always run: matched must_run policy"
    );
}

#[test]
#[ignore = "requires Java 17+ and Maven with the single-module fixture's dependencies"]
fn records_agent_replacement_at_same_path_invalidates_no_build_shortcut() {
    let p = Project::of("projects/single-maven");
    write(
        &p.root(),
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true}"#,
    );
    let agent = p.temp.path().join("other-agent.jar");
    let source = p.temp.path().join("OtherAgent.java");
    let classes = p.temp.path().join("agent-classes");
    fs::create_dir(&classes).unwrap();
    let manifest = p.temp.path().join("agent.mf");
    fs::write(&manifest, "Premain-Class: OtherAgent\n").unwrap();
    let build = |version| {
        fs::write(&source, format!("public class OtherAgent {{ public static void premain(String options) {{}} public static int version() {{ return {version}; }} }}")).unwrap();
        let output = Command::new("javac")
            .args(["--release", "17", "-d"])
            .arg(&classes)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = Command::new("jar")
            .args(["--create", "--file"])
            .arg(&agent)
            .arg("--manifest")
            .arg(&manifest)
            .arg("-C")
            .arg(&classes)
            .arg(".")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    build(1);
    let argument = format!("-DargLine=-javaagent:{}", agent.display());
    let (code, first, starts) = p.run(&[&argument]);
    assert_eq!((code, starts), (0, 1), "{first:#}");
    let (code, unchanged, starts) = p.run(&[&argument]);
    assert_eq!((code, starts), (0, 0), "{unchanged:#}");
    build(2);
    let (code, replaced, starts) = p.run(&[&argument]);
    assert_eq!((code, starts), (0, 1), "{replaced:#}");
    assert_eq!(replaced["tests"], first["tests"], "{replaced:#}");
    assert!(
        replaced["reasons"]
            .as_object()
            .unwrap()
            .values()
            .any(|reason| reason.as_str().unwrap().contains("agent:")),
        "{replaced:#}"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn records_skip_unchanged_tests_and_rerun_what_changed() {
    let p = Project::new();
    let first = p.expect("first run", ALL);
    assert!(first["reason"].as_str().unwrap().contains("clean"));
    // The summary counts the suite, without abstract fixtures, and saves nothing yet.
    let summary = &first["summary"];
    assert_eq!(summary["classes_run"], ALL.len(), "{summary:#}");
    assert_eq!(summary["classes_total"], ALL.len(), "{summary:#}");
    assert_eq!(summary["cases_run"], summary["cases_total"], "{summary:#}");
    assert_eq!(summary["saved_seconds"], 0.0, "{summary:#}");
    assert!(summary.get("unmeasured").is_none(), "{summary:#}");
    let record: Value = serde_json::from_slice(
        &fs::read(p.root().join(".sieve/records/example.OrderFlowTest.json")).unwrap(),
    )
    .unwrap();
    assert!(record["methods"]
        .as_object()
        .unwrap()
        .contains_key("example/OrderListener#on(Lexample/OrderPlaced;)V"));
    assert_eq!(
        fs::read_to_string(p.root().join(".sieve/.gitignore")).unwrap(),
        "*\n"
    );

    // Nothing changed since a passing run: no build at all.
    let (code, selection, starts) = p.run(&[]);
    assert_eq!((code, starts), (0, 0), "{selection:#}");
    assert_eq!(selection["mode"], "NONE");
    assert_eq!(selection["summary"]["classes_run"], 0);
    assert_eq!(selection["summary"]["classes_total"], ALL.len());
    assert_eq!(
        selection["summary"]["cases_total"],
        first["summary"]["cases_total"]
    );

    // A build without edits runs no tests, and without `clean`.
    let calculator = "src/main/java/example/Calculator.java";
    fs::write(
        p.root().join(calculator),
        fs::read(p.root().join(calculator)).unwrap(),
    )
    .unwrap();
    let selection = p.expect("touched", &[]);
    assert!(selection["reason"]
        .as_str()
        .unwrap()
        .contains("incremental"));

    p.edit(
        calculator,
        "return a + b;",
        "int sum = a + b;\n        return sum;",
    );
    let selection = p.expect("body edit", &["AdditionTest"]);
    let summary = &selection["summary"];
    assert_eq!(summary["classes_run"], 1, "{summary:#}");
    assert_eq!(summary["classes_total"], ALL.len(), "{summary:#}");
    assert_eq!(summary["cases_total"], first["summary"]["cases_total"]);
    assert!(
        summary["saved_seconds"].as_f64().unwrap() > 0.0,
        "{summary:#}"
    );
    assert_eq!(
        selection["reasons"]["example.AdditionTest"],
        "Changed method: example/Calculator#add(II)I"
    );
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Unchanged test record"
    );
    p.edit(
        calculator,
        "    public int multiply",
        "    // Comments leave bytecode alone.\n    public int multiply",
    );
    p.expect("comment", &[]);

    // A failing test runs until it passes.
    p.edit(calculator, "return sum;", "return sum + 1;");
    let (code, selection, _) = p.run(&[]);
    assert_eq!(
        (code, names(&selection["tests"])),
        (1, set(&["AdditionTest"]))
    );
    p.edit(calculator, "return sum + 1;", "return sum;");
    let selection = p.expect("after failure", &["AdditionTest"]);
    assert_eq!(
        selection["reasons"]["example.AdditionTest"],
        "Failed last time"
    );

    // Explicitly requested tests always run.
    let (code, selection, _) = p.run(&["-Dtest=FormatterTest"]);
    assert_eq!(
        (code, names(&selection["tests"])),
        (0, set(&["FormatterTest"]))
    );
    // Restoring the default invocation reruns records made under different Maven properties.
    p.expect(
        "default invocation after explicit selection",
        &["FormatterTest"],
    );

    // Framework dispatch, context startup, and resources read at startup.
    p.edit(
        "src/main/java/example/OrderListener.java",
        "log.add(\"placed \" + event.id());",
        "String entry = \"placed \" + event.id();\n        log.add(entry);",
    );
    p.expect("listener", &["OrderFlowTest"]);
    p.edit(
        "src/main/java/example/GreetingService.java",
        "this.prefix = prefix;",
        "this.prefix = prefix.trim();",
    );
    let selection = p.expect("bean constructor", GREETING);
    assert_eq!(
        selection["reasons"]["example.GreetingTest"],
        "Changed method: example/GreetingService#<init>(Ljava/lang/String;)V"
    );
    assert_eq!(
        selection["reasons"]["example.OrderFlowTest"],
        "Unchanged test record"
    );
    p.edit(
        "src/main/resources/application.properties",
        "app.greeting.prefix=Hello",
        "app.greeting.prefix=Hello\napp.unused=1",
    );
    p.expect("configuration", &with(BOOT, &["GreetingControllerTest"]));
    p.edit(
        "src/test/resources/prices.json",
        "\"pear\": 4",
        "\"pear\": 5",
    );
    p.expect("classpath fixture", &["PriceTest"]);
    p.edit("src/test/resources/limits.txt", "max=10", "max=10\n");
    p.expect("fixture read by path", &["LimitsTest"]);

    // Structural changes and wiring.
    p.edit(
        "src/main/java/example/LoudGreeter.java",
        "public class LoudGreeter extends Greeter {",
        "public class LoudGreeter extends Greeter {\n    @Override\n    public String greet(String name) {\n        return super.greet(name);\n    }\n",
    );
    let selection = p.expect("override", &["GreeterTest"]);
    assert_eq!(
        selection["reasons"]["example.GreeterTest"],
        "Structural change: example/LoudGreeter"
    );
    write(
        &p.root(),
        "src/main/java/example/Clock.java",
        "package example;\n\n@org.springframework.stereotype.Component\npublic class Clock {}\n",
    );
    // Nothing uses the new component; one full context test checks that the context starts.
    let (code, selection, _) = p.run(&[]);
    assert_eq!(code, 0, "{selection:#}");
    let ran = names(&selection["tests"]);
    assert_eq!(ran.len(), 1, "{selection:#}");
    let check = ran.iter().next().unwrap();
    assert!(BOOT.contains(&check.as_str()), "{selection:#}");
    assert!(selection["reasons"][format!("example.{check}")]
        .as_str()
        .unwrap()
        .starts_with(
            "Startup check for changes it does not use: Spring wiring changed: example/Clock"
        ));

    // A resource that was looked up but absent counts once it appears.
    write(
        &p.root(),
        "src/main/resources/application-default.properties",
        "app.greeting.prefix=Hello\n",
    );
    // Its only key is read by the greeting service, through a placeholder.
    let selection = p.expect("new profile file", GREETING);
    assert_eq!(
        selection["reasons"]["example.GreetingTest"],
        "Changed configuration app.greeting.prefix in target/classes/application-default.properties, read by example/GreetingService"
    );
    // A new fixture with the test that reads it runs only that test.
    write(&p.root(), "src/test/resources/extra.json", "{}\n");
    write(
        &p.root(),
        "src/test/java/example/ExtraTest.java",
        "package example;\n\nclass ExtraTest {\n    @org.junit.jupiter.api.Test\n    void reads() throws Exception {\n        try (var in = ExtraTest.class.getResourceAsStream(\"/extra.json\")) {\n            org.junit.jupiter.api.Assertions.assertNotNull(in);\n        }\n    }\n}\n",
    );
    p.expect("new fixture and test", &["ExtraTest"]);
    // An ignored test failure does not count as a pass.
    let formatter = "src/main/java/example/Formatter.java";
    p.edit(formatter, "\"#\" + value", "\"!\" + value");
    let (code, selection, _) = p.run(&["-Dmaven.test.failure.ignore=true"]);
    assert_eq!(code, 0, "Maven's status stays");
    assert!(
        selection["reason"].as_str().unwrap().contains("failed: 1"),
        "{selection:#}"
    );
    p.edit(formatter, "\"!\" + value", "\"#\" + value");
    let selection = p.expect("after an ignored failure", &with(ALL, &["ExtraTest"]));
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Failed last time"
    );

    // A deleted resource cleans the build output, so the test that needs it fails.
    fs::remove_file(p.root().join("src/test/resources/prices.json")).unwrap();
    let (code, selection, starts) = p.run(&[]);
    assert_eq!((code, starts), (1, 1), "{selection:#}");
    assert!(selection["reason"]
        .as_str()
        .unwrap()
        .contains("clean: Deleted"));
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn plain_maven_gets_the_same_selection_through_java_options() {
    let p = Project::new();
    p.expect("first run", ALL);
    p.edit(
        "src/main/java/example/Formatter.java",
        "return \"#\" + value;",
        "String text = \"#\" + value;\n        return text;",
    );
    let root = p.root();
    let env = p
        .command(&["env", "--workspace", root.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        env.status.success(),
        "{}",
        String::from_utf8_lossy(&env.stderr)
    );
    let options = String::from_utf8(env.stdout).unwrap();
    let maven = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let output = Command::new(maven)
        .current_dir(&root)
        .args(["-B", "test"])
        .args(std::env::var_os("IMPACT_OFFLINE").map(|_| "-o"))
        .env("JDK_JAVA_OPTIONS", options.trim())
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("Tests run: 1, Failures: 0"), "{log}");
    assert!(log.contains("in example.FormatterTest"), "{log}");
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn tests_without_records_fall_back_to_static_selection_against_the_base() {
    let p = Project::new();
    p.expect("first run", ALL);
    fs::remove_dir_all(p.root().join(".sieve/records")).unwrap();
    p.edit(
        "src/main/java/example/Calculator.java",
        "return a * b;",
        "int product = a * b;\n        return product;",
    );
    let (code, selection, _) = p.run_with(&["--base", "HEAD"], &[]);
    assert_eq!(code, 0, "{selection:#}");
    // Both tests reach the changed class; neither has a record.
    assert_eq!(
        names(&selection["tests"]),
        set(&["AdditionTest", "MultiplicationTest"])
    );
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "No record; reaches no change since the base"
    );
    // Without a base, tests without a record run.
    fs::remove_dir_all(p.root().join(".sieve/records")).unwrap();
    p.edit(
        "src/main/java/example/Calculator.java",
        "int product",
        "int result",
    );
    p.edit(
        "src/main/java/example/Calculator.java",
        "return product;",
        "return result;",
    );
    p.expect("no base", ALL);

    // The listener has no direct callers. Its new bytecode no longer shows why it mattered.
    fs::remove_dir_all(p.root().join(".sieve/records")).unwrap();
    git(
        p.root().to_str().unwrap(),
        &["checkout", "--", "src/main/java/example/Calculator.java"],
    );
    let listener = "src/main/java/example/OrderListener.java";
    p.edit(listener, "@Component\n", "");
    p.edit(listener, "    @Async\n    @EventListener\n", "");
    let (code, selection, _) = p.run_with(&["--base", "HEAD"], &[]);
    assert_eq!(code, 1, "{selection:#}");
    let reports = success(&[
        "fixtures",
        "reports",
        "--tool",
        "maven",
        "--workspace",
        p.root().to_str().unwrap(),
    ]);
    assert_eq!(
        reports["failed"],
        serde_json::json!([".:unit:example.OrderFlowTest"])
    );
}

#[test]
fn extracted_agent_is_verified_and_replaced() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    write(
        &root,
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true}"#,
    );
    write(&root, "pom.xml", "<project/>");
    let env = || {
        Command::new(BIN)
            .args(["env", "--workspace", root.to_str().unwrap()])
            .env("SIEVE_CACHE_DIR", temp.path().join("cache"))
            .output()
            .unwrap()
    };
    let output = env();
    if !output.status.success() {
        // Built without the agent.
        assert!(String::from_utf8_lossy(&output.stderr).contains("without the agent"));
        return;
    }
    let line = String::from_utf8(output.stdout).unwrap();
    let jar = line
        .trim()
        .strip_prefix("-javaagent:")
        .and_then(|l| l.split_once('='))
        .map(|(jar, _)| PathBuf::from(jar))
        .unwrap();
    let original = fs::read(&jar).unwrap();
    fs::write(&jar, b"tampered").unwrap();
    assert!(env().status.success());
    assert_eq!(fs::read(&jar).unwrap(), original);
    assert!(jar.with_file_name("sieve-probe.jar").is_file());
}

#[test]
#[ignore = "requires a Java 17+ JDK and Maven with the sample's dependencies"]
fn local_records_invalidate_properties_environment_and_preserved_metadata_edits() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    copy(
        &Path::new(ROOT).join("samples/selective-performance"),
        &root,
    );
    write(
        &root,
        "impact.json",
        r#"{"tool":"maven","modules":{".":[]},"records":true,"record_env":["SIEVE_SAMPLE_ENV"]}"#,
    );
    let test = root.join("src/test/java/example/PriceTest.java");
    let text = fs::read_to_string(&test).unwrap();
    assert!(text.contains("assertEquals(12, new Price().total(10, 2));"));
    fs::write(&test, text.replace("assertEquals(12, new Price().total(10, 2));", "assertEquals(12, new Price().total(10, 2));\n        org.junit.jupiter.api.Assertions.assertNotEquals(\"unsafe\", System.getProperty(\"sample.flavor\"));\n        org.junit.jupiter.api.Assertions.assertNotEquals(\"unsafe\", System.getenv(\"SIEVE_SAMPLE_ENV\"));")).unwrap();
    git(root.to_str().unwrap(), &["init", "-q"]);
    commit(&root, "base");
    let maven = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let run = |flavor: &str, environment: &str, options: &[&str]| {
        let selection = temp.path().join("selection.json");
        let output = Command::new(BIN)
            .args([
                "run",
                "--workspace",
                root.to_str().unwrap(),
                "--executable",
                &maven,
                "--output",
                selection.to_str().unwrap(),
            ])
            .args(options)
            .args([
                "--",
                "-q",
                "-Dsample.delay.ms=0",
                &format!("-Dsample.flavor={flavor}"),
            ])
            .args(std::env::var_os("IMPACT_OFFLINE").map(|_| "-o"))
            .env("SIEVE_SAMPLE_ENV", environment)
            .env("SIEVE_CACHE_DIR", temp.path().join("cache"))
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&fs::read(&selection).unwrap_or_default())
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&output.stderr)));
        (output.status.code().unwrap(), value)
    };
    let (code, first) = run("safe", "safe", &[]);
    assert_eq!(code, 0, "{first:#}");
    let (code, unchanged) = run("safe", "safe", &[]);
    assert_eq!(code, 0, "{unchanged:#}");
    assert_eq!(unchanged["mode"], "NONE");
    assert!(unchanged["reason"]
        .as_str()
        .unwrap()
        .contains("no build started"));
    let (code, properties) = run("unsafe", "safe", &[]);
    assert_eq!(code, 1, "{properties:#}");
    assert!(names(&properties["tests"]).contains("PriceTest"));
    assert_eq!(run("safe", "safe", &[]).0, 0);
    fs::remove_dir_all(root.join(".sieve/records")).unwrap();
    let (code, absent_records) = run("unsafe", "safe", &["--base", "HEAD"]);
    assert_eq!(code, 1, "{absent_records:#}");
    assert!(names(&absent_records["tests"]).contains("PriceTest"));
    assert_eq!(run("safe", "safe", &[]).0, 0);
    let (code, environment) = run("safe", "unsafe", &[]);
    assert_eq!(code, 1, "{environment:#}");
    assert!(names(&environment["tests"]).contains("PriceTest"));
    assert_eq!(run("safe", "safe", &[]).0, 0);
    // Old record schemas cannot authorize dropping a test, even when its bytecode matches.
    let record = root.join(".sieve/records/example.PriceTest.json");
    let mut old: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("context");
    fs::write(&record, serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(&test, fs::read(&test).unwrap()).unwrap();
    let (code, migrated) = run("safe", "safe", &[]);
    assert_eq!(code, 0, "{migrated:#}");
    assert!(names(&migrated["tests"]).contains("PriceTest"));
    let source = root.join("src/main/java/example/Price.java");
    let metadata = fs::metadata(&source).unwrap();
    let text = fs::read_to_string(&source).unwrap();
    fs::write(&source, text.replace("price + tax", "price - tax")).unwrap();
    fs::File::options()
        .write(true)
        .open(source)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
        .unwrap();
    let (code, content) = run("safe", "safe", &[]);
    assert_eq!(code, 1, "{content:#}");
    assert!(content["reason"]
        .as_str()
        .unwrap()
        .contains("unchanged metadata"));
    assert_eq!(names(&content["tests"]), set(&["PriceTest"]));
    assert_eq!(names(&content["skipped"]), set(&["SlowUnrelatedTest"]));
}

#[test]
#[ignore = "requires Docker, a Java 21+ JDK, and Maven"]
fn container_reuse_keeps_containers_between_runs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    copy(&Path::new(ROOT).join("projects/records-reuse"), &root);
    let maven = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let ids = || -> Vec<String> {
        fs::read_to_string(root.join("target/container-ids.txt"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let run = |options: &[&str]| {
        let mut command = Command::new(BIN);
        command
            .args([
                "run",
                "--workspace",
                root.to_str().unwrap(),
                "--executable",
                &maven,
            ])
            .args(options)
            .args(["--", "-q", "-Dtest=ReusedContainerTest"])
            .args(std::env::var_os("IMPACT_OFFLINE").map(|_| "-o"))
            .env("SIEVE_CACHE_DIR", temp.path().join("cache"))
            .env_remove("TESTCONTAINERS_REUSE_ENABLE");
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    run(&["--with", "reuse"]);
    run(&["--with", "reuse"]);
    run(&["--without", "reuse"]);
    let ids = ids();
    for id in BTreeSet::<&String>::from_iter(&ids) {
        let _ = Command::new("docker").args(["rm", "-f", id]).output();
    }
    assert_eq!(ids.len(), 3, "{ids:?}");
    assert_eq!(ids[0], ids[1], "reuse keeps the container between runs");
    assert_ne!(ids[1], ids[2], "--without reuse starts a new one");
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn catalog_times_edits_and_planted_bugs_catch_a_broken_selector() {
    let temp = tempfile::tempdir().unwrap();
    let catalog = temp.path().join("catalog.json");
    fs::write(
        &catalog,
        r#"{"edits": [
            {"name": "add", "kind": "body", "file": "src/main/java/example/Calculator.java",
             "search": "        return a + b;", "replace": "        int sum = a + b;\n        return sum;"},
            {"name": "docs", "kind": "docs", "file": "README.md", "content": "notes\n"}
        ]}"#,
    )
    .unwrap();
    let catalog_run = |output: &str, broken: bool| {
        let output = temp.path().join(output);
        let mut command = Command::new(BIN);
        command
            .args(["catalog", "--workspace"])
            .arg(Path::new(ROOT).join("projects/records"))
            .arg("--catalog")
            .arg(&catalog)
            .args(["--samples", "1", "--plant", "--commits", "5", "--output"])
            .arg(&output)
            .arg("--")
            .args(std::env::var_os("IMPACT_OFFLINE").map(|_| "-o"))
            .env("SIEVE_CACHE_DIR", temp.path().join("cache"));
        if broken {
            command.env("SIEVE_BROKEN_SELECTOR", "1");
        }
        let status = command.output().unwrap();
        let report: Value =
            serde_json::from_slice(&fs::read(output.join("catalog.json")).unwrap_or_default())
                .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&status.stderr)));
        (status.status.code().unwrap(), report)
    };
    let (code, report) = catalog_run("good", false);
    assert_eq!(code, 0, "{report:#}");
    let edit = &report["edits"][0];
    assert_eq!(edit["selection"]["mode"], "SUBSET");
    assert_eq!(
        edit["selection"]["tests"],
        serde_json::json!(["example.AdditionTest"])
    );
    for run in edit["result"]["runs"]
        .as_array()
        .unwrap()
        .iter()
        .chain(report["native"]["runs"].as_array().unwrap())
    {
        let phases: f64 = run["phases"]
            .as_object()
            .unwrap()
            .values()
            .map(|v| v.as_f64().unwrap())
            .sum();
        assert!(
            (phases - run["seconds"].as_f64().unwrap()).abs() < 1e-6,
            "{run:#}"
        );
    }
    assert_eq!(report["edits"][1]["selection"]["mode"], "NONE");
    let planted = &report["planted"][0];
    assert!(planted["detected"].as_bool().unwrap(), "{planted:#}");
    // The planted run decides with the records of the normal runs, so it runs fewer tests;
    // selecting everything would make "no missed failure" hold trivially.
    assert!(
        planted["selected_cases"].as_u64().unwrap() < planted["full_cases"].as_u64().unwrap(),
        "{planted:#}"
    );
    assert_eq!(report["missed_failures"], 0);
    // The fixture itself is never edited.
    assert!(!Path::new(ROOT).join("projects/records/README.md").exists());
    let (code, report) = catalog_run("broken", true);
    assert_eq!(code, 1, "{report:#}");
    assert!(report["missed_failures"].as_u64().unwrap() > 0);
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn commit_walk_carries_records_forward_and_cleans_after_deletions() {
    let p = Project::new();
    let root = p.root();
    p.edit(
        "src/main/java/example/Calculator.java",
        "return a + b;",
        "int sum = a + b;\n        return sum;",
    );
    commit(&root, "body edit");
    fs::remove_file(root.join("src/test/java/example/LimitsTest.java")).unwrap();
    fs::remove_file(root.join("src/test/resources/limits.txt")).unwrap();
    commit(&root, "delete a test and its fixture");
    p.edit(
        "src/test/resources/prices.json",
        "\"pear\": 4",
        "\"pear\": 5",
    );
    commit(&root, "fixture edit");
    write(&root, "README.md", "Notes\n");
    commit(&root, "docs");
    let walk = |broken: bool| {
        let output = p
            .temp
            .path()
            .join(if broken { "broken.json" } else { "walk.json" });
        let mut command = p.command(&[
            "replay",
            "--workspace",
            root.to_str().unwrap(),
            "--walk",
            "--plant",
            "--commits",
            "4",
            "--output",
            output.to_str().unwrap(),
            "--",
        ]);
        command.args(std::env::var_os("IMPACT_OFFLINE").map(|_| "-o"));
        if broken {
            command.env("SIEVE_BROKEN_SELECTOR", "1");
        }
        let status = command.output().unwrap();
        let report: Value = serde_json::from_slice(&fs::read(&output).unwrap_or_default())
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&status.stderr)));
        (status.status.code().unwrap(), report)
    };
    let (code, report) = walk(false);
    assert_eq!(code, 0, "{:#}", report["summary"]);
    let records = report["records"].as_array().unwrap();
    let tests = |i: usize| names(&records[i]["selection"]["tests"]);
    assert_eq!(
        tests(0),
        set(&["AdditionTest"]),
        "{:#}",
        records[0]["selection"]
    );
    assert_eq!(records[0]["clean"], false);
    assert_eq!(records[1]["clean"], true, "{:#}", records[1]["selection"]);
    assert_eq!(
        tests(2),
        set(&["PriceTest"]),
        "{:#}",
        records[2]["selection"]
    );
    assert_eq!(records[3]["selection"]["mode"], "NONE");
    assert_eq!(
        records[0]["planted"]["detected"], true,
        "{:#}",
        records[0]["planted"]
    );
    assert_eq!(report["summary"]["missed_failures"], 0);
    let (code, report) = walk(true);
    assert_eq!(code, 1, "{:#}", report["summary"]);
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn records_cover_shared_state_annotations_and_context_structure() {
    let p = Project::new();
    p.expect("first run", ALL);
    // Static state read by two tests, initialized by whichever ran first.
    p.edit(
        "src/main/java/example/Defaults.java",
        "List.of(\"a\", \"b\")",
        "List.of(\"a\", \"b\", \"c\")",
    );
    p.expect("static field", &["DefaultsFirstTest", "DefaultsSecondTest"]);
    // A composed annotation configures the tests that carry it.
    let annotation = "src/test/java/example/AppTest.java";
    p.edit(annotation, "prefix=Hello", "prefix=Hi");
    let (code, selection, _) = p.run(&[]);
    assert_eq!(code, 1, "{selection:#}");
    assert_eq!(names(&selection["tests"]), set(&["ComposedGreetingTest"]));
    p.edit(annotation, "prefix=Hi", "prefix=Hello");
    p.expect("annotation restored", &["ComposedGreetingTest"]);
    // The parent of a context hierarchy starts for the test too.
    p.edit(
        "src/test/java/hierarchy/ParentConfig.java",
        "return new StringBuilder(\"parent\").toString();",
        "return String.valueOf(new StringBuilder(\"parent\"));",
    );
    p.expect("hierarchy parent", &["HierarchyTest"]);
    // Test property files count for every test sharing the context.
    p.edit(
        "src/test/resources/greeting-it.properties",
        "app.greeting.prefix=Hello",
        "app.greeting.prefix=Hello\nextra=1",
    );
    p.expect(
        "test property file",
        &["PropertySourceFirstTest", "PropertySourceSecondTest"],
    );
    // Structural changes: a method annotation, a removed method, and a new supertype.
    p.edit(
        "src/main/java/example/Calculator.java",
        "    public int multiply",
        "    @Deprecated\n    public int multiply",
    );
    p.expect("method annotation", &["AdditionTest", "MultiplicationTest"]);
    p.edit(
        "src/main/java/example/LoudGreeter.java",
        "    public String shout(String name) {\n        return greet(name).toUpperCase();\n    }\n",
        "",
    );
    p.expect("removed method", &["GreeterTest"]);
    p.edit(
        "src/main/java/example/Square.java",
        "implements Shape",
        "implements Shape, java.io.Serializable",
    );
    p.expect("supertype", &["ShapeTest"]);
    // A constructor that calls out of its class counts for every context constructing it.
    let service = "src/main/java/example/GreetingService.java";
    p.edit(
        service,
        "this.prefix = prefix;",
        "this.prefix = prefix;\n        System.out.println(\"greeting service\");",
    );
    p.expect("constructor with side effects", BOOT);
    // Comments and formatting change no configuration key.
    p.edit(
        "src/main/resources/application.properties",
        "app.greeting.prefix=Hello",
        "# The greeting's first word.\napp.greeting.prefix = Hello",
    );
    p.expect("configuration comment", &[]);
}

#[test]
#[ignore = "requires a Java 17+ JDK and Maven with the sample's dependencies"]
fn failsafe_tests_of_the_packaged_jar_record_main_code() {
    // Failsafe runs integration tests against the jar the build packaged, not
    // `target/classes`; their records must still hold the main code they ran.
    let p = Project::of("samples/bookstore");
    fs::write(
        p.root().join("impact.json"),
        "{\"tool\": \"maven\", \"modules\": {\".\": []}, \"records\": true}\n",
    )
    .unwrap();
    commit(&p.root(), "local mode");
    let fast = ["-Dbookstore.setupMillis=0"];
    let (code, selection, _) = p.run(&fast);
    assert_eq!(code, 0, "{selection:#}");
    p.edit(
        "src/main/java/bookstore/orders/Inventory.java",
        "        int available = stock.getOrDefault(isbn, 0);",
        "        int available = stock.getOrDefault(isbn, 0) + 0;",
    );
    let (code, selection, _) = p.run(&fast);
    assert_eq!(code, 0, "{selection:#}");
    assert_eq!(
        names(&selection["tests"]),
        set(&["InventoryTest", "OrderServiceIT"]),
        "{selection:#}"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn records_member_annotations_select_only_callers() {
    let p = Project::new();
    let controller = "src/main/java/example/GreetingController.java";
    p.edit(
        controller,
        "@RequestParam String name",
        "@RequestParam(\"name\") String name",
    );
    p.edit(
        controller,
        "    @GetMapping(\"/greet\")",
        "    @GetMapping(\"/status\")\n    public String status() { return \"ok\"; }\n\n    @GetMapping(\"/greet\")",
    );
    write(
        &p.root(),
        "src/test/java/example/ControllerStatusTest.java",
        r#"package example;
import static org.springframework.test.web.servlet.request.MockMvcRequestBuilders.get;
import static org.springframework.test.web.servlet.result.MockMvcResultMatchers.content;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.boot.test.autoconfigure.web.servlet.WebMvcTest;
import org.springframework.test.context.bean.override.mockito.MockitoBean;
import org.springframework.test.web.servlet.MockMvc;
@WebMvcTest(GreetingController.class)
class ControllerStatusTest {
    @Autowired MockMvc mvc;
    @MockitoBean GreetingService service;
    @Test void status() throws Exception {
        mvc.perform(get("/status")).andExpect(content().string("ok"));
    }
}
"#,
    );
    let rejected = fs::read_to_string(
        p.root()
            .join("src/test/java/example/GreetingControllerTest.java"),
    )
    .unwrap()
    .replace("GreetingControllerTest", "RejectedGreetingTest")
    .replace(".param(\"name\",", ".param(\"guest\",")
    .replace(
        "content().string(\"mocked\")",
        "org.springframework.test.web.servlet.result.MockMvcResultMatchers.status().isBadRequest()",
    );
    write(
        &p.root(),
        "src/test/java/example/RejectedGreetingTest.java",
        rejected,
    );
    p.expect(
        "first run",
        &with(ALL, &["ControllerStatusTest", "RejectedGreetingTest"]),
    );
    p.edit(
        controller,
        "@RequestParam(\"name\")",
        "@RequestParam(\"guest\")",
    );
    let (code, selection, starts) = p.run(&[]);
    assert_eq!((code, starts), (1, 1), "{selection:#}");
    let ran = names(&selection["tests"]);
    assert!(ran.contains("GreetingControllerTest"), "{selection:#}");
    assert!(ran.contains("RejectedGreetingTest"), "{selection:#}");
    assert!(!ran.contains("ControllerStatusTest"), "{selection:#}");
    assert!(
        ran.iter().all(|t| t == "GreetingControllerTest"
            || t == "RejectedGreetingTest"
            || BOOT.contains(&t.as_str())),
        "{selection:#}"
    );
    assert_eq!(
        selection["reasons"]["example.GreetingControllerTest"],
        "Spring wiring changed: example/GreetingController#greet(Ljava/lang/String;)Ljava/lang/String;"
    );
    p.edit(
        controller,
        "@RequestParam(\"guest\")",
        "@RequestParam(\"name\")",
    );
    p.expect(
        "failed caller reruns after restoring its parameter",
        &["GreetingControllerTest", "RejectedGreetingTest"],
    );

    // Old snapshots cannot establish that an annotation edit left the structure unchanged.
    for entry in fs::read_dir(p.root().join(".sieve/snapshots")).unwrap() {
        let path = entry.unwrap().path();
        let mut snapshot: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for shape in snapshot.as_object_mut().unwrap().values_mut() {
            shape.as_object_mut().unwrap().remove("structure");
        }
        fs::write(path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    }
    p.edit(
        controller,
        "@RequestParam(\"name\")",
        "@RequestParam(\"guest\")",
    );
    let (code, selection, _) = p.run(&[]);
    assert_eq!(code, 1, "{selection:#}");
    assert!(
        names(&selection["tests"])
            .is_superset(&set(&["GreetingControllerTest", "ControllerStatusTest"])),
        "{selection:#}"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn records_intercepted_method_attempts_select_only_callers() {
    let p = Project::new();
    let service = "src/test/java/intercepted/CachedService.java";
    write(
        &p.root(),
        service,
        r#"package intercepted;
@org.springframework.stereotype.Component
public class CachedService {
    @org.springframework.cache.annotation.Cacheable("before")
    public String cached() { throw new AssertionError("body must not run"); }
    public String status() { return "ok"; }
    static Object proxy() {
        var factory = new org.springframework.aop.framework.ProxyFactory(new CachedService());
        factory.addAdvice((org.aopalliance.intercept.MethodInterceptor) invocation -> {
            if (invocation.getMethod().getName().equals("cached")) {
                return invocation.getMethod().getAnnotation(org.springframework.cache.annotation.Cacheable.class).value()[0];
            }
            return invocation.proceed();
        });
        return factory.getProxy();
    }
}
"#,
    );
    for (test, method, value) in [
        ("CachedTest", "cached", "before"),
        ("StatusTest", "status", "ok"),
    ] {
        write(
            &p.root(),
            &format!("src/test/java/intercepted/{test}.java"),
            format!(
                "package intercepted;\nclass {test} {{\n    @org.junit.jupiter.api.Test void call() throws Exception {{\n        Object proxy = CachedService.proxy();\n        org.junit.jupiter.api.Assertions.assertEquals(\"{value}\", proxy.getClass().getMethod(\"{method}\").invoke(proxy));\n    }}\n}}\n"
            ),
        );
    }
    p.expect("first run", &with(ALL, &["CachedTest", "StatusTest"]));
    let record: Value = serde_json::from_slice(
        &fs::read(p.root().join(".sieve/records/intercepted.CachedTest.json")).unwrap(),
    )
    .unwrap();
    assert!(record["methods"]
        .as_object()
        .unwrap()
        .contains_key("intercepted/CachedService#cached()Ljava/lang/String;"));
    p.edit(service, "Cacheable(\"before\")", "Cacheable(\"after\")");
    let (code, selection, _) = p.run(&[]);
    assert_eq!(code, 1, "{selection:#}");
    let ran = names(&selection["tests"]);
    assert!(ran.contains("CachedTest"), "{selection:#}");
    assert_eq!(ran.len(), 2, "{selection:#}");
    assert!(
        ran.iter()
            .all(|t| t == "CachedTest" || BOOT.contains(&t.as_str())),
        "{selection:#}"
    );
    assert_eq!(
        selection["reasons"]["intercepted.CachedTest"],
        "Spring wiring changed: intercepted/CachedService#cached()Ljava/lang/String;"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn records_share_lazy_singleton_initialization_in_both_test_orders() {
    for order in ["alphabetical", "reversealphabetical"] {
        let p = Project::new();
        write(
            &p.root(),
            "src/test/java/lazy/LazyConfig.java",
            r#"package lazy;
import java.io.IOException;
import java.nio.charset.StandardCharsets;
import org.springframework.context.annotation.*;
@Configuration
class LazyConfig {
    @Bean @Lazy LazyState lazyState() throws IOException {
        try (var in = LazyConfig.class.getResourceAsStream("/lazy.txt")) {
            return new LazyState(new String(in.readAllBytes(), StandardCharsets.UTF_8));
        }
    }
    @Bean @Lazy String broken() { throw new IllegalStateException("broken bean"); }
    @Bean @Lazy org.springframework.beans.factory.FactoryBean<LazyState> factoryState() {
        return new org.springframework.beans.factory.FactoryBean<>() {
            public LazyState getObject() throws IOException {
                try (var in = LazyConfig.class.getResourceAsStream("/factory.txt")) {
                    return new LazyState(new String(in.readAllBytes(), StandardCharsets.UTF_8));
                }
            }
            public Class<?> getObjectType() { return LazyState.class; }
        };
    }
    @Bean @Lazy org.springframework.beans.factory.FactoryBean<String> brokenFactory() {
        return new org.springframework.beans.factory.FactoryBean<>() {
            public String getObject() throws IOException { throw new IOException("broken product"); }
            public Class<?> getObjectType() { return String.class; }
        };
    }
}
class LazyState {
    final String value;
    LazyState(String value) { this.value = value; }
    String value() { return value; }
}
"#,
        );
        for name in ["LazyFirstTest", "LazySecondTest"] {
            let extra = if name == "LazyFirstTest" {
                r#"@Test void failedCreationRestoresTheTestBucket() throws Exception {
        assertThrows(org.springframework.beans.BeansException.class, () -> context.getBean("broken"));
        assertThrows(org.springframework.beans.BeansException.class, () -> context.getBean("brokenFactory"));
        try (var in = getClass().getResourceAsStream("/only-first.txt")) {
            assertEquals("own", new String(in.readAllBytes(), java.nio.charset.StandardCharsets.UTF_8));
        }
    }"#
            } else {
                ""
            };
            write(
                &p.root(),
                &format!("src/test/java/lazy/{name}.java"),
                format!(
                    r#"package lazy;
import static org.junit.jupiter.api.Assertions.*;
import org.junit.jupiter.api.Test;
import org.springframework.beans.factory.annotation.Autowired;
import org.springframework.context.ApplicationContext;
import org.springframework.test.context.junit.jupiter.SpringJUnitConfig;
@SpringJUnitConfig(LazyConfig.class)
class {name} {{
    @Autowired ApplicationContext context;
    @Test void readsSharedState() {{
        assertEquals("ready", context.getBean("lazyState", LazyState.class).value());
        assertEquals("factory", context.getBean("factoryState", LazyState.class).value());
    }}
    {extra}
}}
"#
                ),
            );
        }
        write(&p.root(), "src/test/resources/lazy.txt", "ready");
        write(&p.root(), "src/test/resources/factory.txt", "factory");
        write(&p.root(), "src/test/resources/only-first.txt", "own");
        let option = format!("-Dsurefire.runOrder={order}");
        let (code, selection, starts) = p.run(&[&option]);
        assert_eq!((code, starts), (0, 1), "{order}: {selection:#}");
        assert_eq!(
            names(&selection["tests"]),
            set(&with(ALL, &["LazyFirstTest", "LazySecondTest"]))
        );
        for name in ["LazyFirstTest", "LazySecondTest"] {
            let path = p.root().join(format!(".sieve/records/lazy.{name}.json"));
            let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let files = record["files"].as_object().unwrap();
            assert!(
                files.keys().any(|f| f.ends_with("/lazy.txt")),
                "{order}: {name}: {record:#}"
            );
            assert!(
                files.keys().any(|f| f.ends_with("/factory.txt")),
                "{order}: {name}: {record:#}"
            );
            assert_eq!(
                files.keys().any(|f| f.ends_with("/only-first.txt")),
                name == "LazyFirstTest",
                "{order}: {name}: {record:#}"
            );
        }
        p.edit("src/test/resources/factory.txt", "factory", "broken");
        let (code, selection, starts) = p.run(&[&option]);
        assert_eq!((code, starts), (1, 1), "{order}: {selection:#}");
        assert_eq!(
            names(&selection["tests"]),
            set(&["LazyFirstTest", "LazySecondTest"]),
            "{order}: {selection:#}"
        );
        assert!(
            selection["reason"].as_str().unwrap().contains("failed: 2"),
            "{selection:#}"
        );
    }
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn context_attribution_holds_in_reverse_test_class_order() {
    let p = Project::new();
    let reverse = ["-Dsurefire.runOrder=reversealphabetical"];
    let expect = |label: &str, ran: &[&str]| {
        let (code, selection, starts) = p.run(&reverse);
        assert_eq!((code, starts), (0, 1), "{label}: {selection:#}");
        assert_eq!(
            names(&selection["tests"]),
            set(ran),
            "{label}: {selection:#}"
        );
    };
    expect("first run", ALL);
    p.edit(
        "src/main/java/example/OrderListener.java",
        "log.add(\"placed \" + event.id());",
        "String entry = \"placed \" + event.id();\n        log.add(entry);",
    );
    expect("listener", &["OrderFlowTest"]);
    p.edit(
        "src/main/java/example/GreetingService.java",
        "this.prefix = prefix;",
        "this.prefix = prefix.trim();",
    );
    expect("bean constructor", GREETING);
    p.edit(
        "src/test/resources/greeting-it.properties",
        "app.greeting.prefix=Hello",
        "app.greeting.prefix=Hello\nextra=1",
    );
    expect(
        "test property file",
        &["PropertySourceFirstTest", "PropertySourceSecondTest"],
    );
}

#[test]
#[ignore = "requires a Java 17+ JDK and Gradle 8.14+ on PATH (or IMPACT_GRADLE)"]
fn gradle_records_skip_unchanged_tests_on_one_daemon_build() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    copy(&Path::new(ROOT).join("projects/single-gradle"), &root);
    // Tests run on the JDK that runs Gradle; runtime records require Java 17+.
    let build = fs::read_to_string(root.join("build.gradle")).unwrap();
    let build: String = build
        .lines()
        .filter(|l| !l.contains("toolchain"))
        .map(|l| format!("{l}\n"))
        .collect();
    fs::write(root.join("build.gradle"), build).unwrap();
    let mut config: Value =
        serde_json::from_slice(&fs::read(root.join("impact.json")).unwrap()).unwrap();
    config["records"] = Value::Bool(true);
    fs::write(
        root.join("impact.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
    git(root.to_str().unwrap(), &["init", "-q"]);
    commit(&root, "base");
    let gradle = std::env::var("IMPACT_GRADLE").unwrap_or_else(|_| "gradle".into());
    let wrapper = temp.path().join("gradle-counting");
    let starts = temp.path().join("starts");
    executable(
        &wrapper,
        &format!(
            "#!/bin/sh\necho start >> '{}'\nexec '{gradle}' \"$@\"\n",
            starts.display()
        ),
    );
    let count = || {
        fs::read_to_string(&starts)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    };
    let selection = temp.path().join("selection.json");
    let run = |extra: &[&str]| -> (i32, Value, usize) {
        let before = count();
        let mut args = vec![
            "run",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            wrapper.to_str().unwrap(),
            "--output",
            selection.to_str().unwrap(),
            "--",
        ];
        if std::env::var_os("IMPACT_OFFLINE").is_some() {
            args.push("--offline");
        }
        args.extend(extra);
        let status = Command::new(BIN)
            .args(&args)
            .env("SIEVE_CACHE_DIR", temp.path().join("cache"))
            .status()
            .unwrap();
        let selection: Value = serde_json::from_slice(&fs::read(&selection).unwrap()).unwrap();
        (status.code().unwrap(), selection, count() - before)
    };
    let all = set(&[
        "CalculatorIT",
        "CalculatorTest",
        "DiscountTest",
        "GreeterTest",
        "LimitsTest",
        "StringUtilsTest",
    ]);

    let (code, selection, started) = run(&[]);
    assert_eq!((code, started), (0, 1), "{selection:#}");
    assert_eq!(
        names(&selection["tests"]),
        all,
        "first run records every test: {selection:#}"
    );
    assert!(root
        .join(".sieve/records/example.CalculatorTest.json")
        .is_file());

    let (code, selection, started) = run(&[]);
    assert_eq!(
        (code, started),
        (0, 0),
        "unchanged: no build: {selection:#}"
    );
    assert_eq!(selection["mode"], "NONE");

    let source = root.join("src/main/java/example/StringUtils.java");
    let text = fs::read_to_string(&source).unwrap();
    fs::write(
        &source,
        text.replacen("toUpperCase()", "toUpperCase(java.util.Locale.ROOT)", 1),
    )
    .unwrap();
    let (code, selection, started) = run(&[]);
    assert_eq!((code, started), (0, 1), "{selection:#}");
    assert_eq!(
        names(&selection["tests"]),
        set(&["StringUtilsTest"]),
        "{selection:#}"
    );
    assert!(
        !selection["reason"].as_str().unwrap().contains("clean"),
        "Gradle never cleans"
    );

    // A bug in a method body fails the tests that executed it, and the failure propagates.
    let calculator = root.join("src/main/java/example/Calculator.java");
    let text = fs::read_to_string(&calculator).unwrap();
    fs::write(&calculator, text.replacen("a + b;", "a + b + 1;", 1)).unwrap();
    let (code, selection, _) = run(&["--continue"]);
    assert_eq!(code, 1, "{selection:#}");
    assert!(
        names(&selection["tests"]).contains("CalculatorTest"),
        "{selection:#}"
    );
    fs::write(&calculator, text).unwrap();
    let (code, selection, _) = run(&[]);
    assert_eq!(code, 0, "failed tests run until they pass: {selection:#}");
    assert!(
        names(&selection["tests"]).contains("CalculatorTest"),
        "{selection:#}"
    );

    // Named tests always run, although their records are unchanged.
    let (code, selection, started) = run(&["--tests", "example.GreeterTest"]);
    assert_eq!((code, started), (0, 1), "{selection:#}");
    assert_eq!(
        names(&selection["tests"]),
        set(&["GreeterTest"]),
        "{selection:#}"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn version_plugin_properties_do_not_invalidate_records() {
    let p = Project::new();
    // As jgitver does, the build itself passes per-commit values into the test JVM; the
    // environment variables feeding them are not part of the invocation.
    p.edit(
        "pom.xml",
        "<argLine>@{argLine} -XX:TieredStopAtLevel=1</argLine>",
        "<argLine>@{argLine} -XX:TieredStopAtLevel=1</argLine>\n          <systemPropertyVariables>\n            <jgitver.git_sha1_full>${env.SAMPLE_SHA}</jgitver.git_sha1_full>\n            <build.number>${env.SAMPLE_BUILD}</build.number>\n            <sample.mode>${env.SAMPLE_MODE}</sample.mode>\n          </systemPropertyVariables>",
    );
    p.edit(
        "impact.json",
        "\"records\": true",
        "\"records\": true,\n  \"record_ignore_properties\": [\"build.*\"]",
    );
    let run = |sha: &str, build: &str, mode: &str| {
        p.run_in(
            &[
                ("SAMPLE_SHA", sha),
                ("SAMPLE_BUILD", build),
                ("SAMPLE_MODE", mode),
            ],
            &[],
            &[],
        )
    };
    let (code, first, _) = run("commit-one-sha", "1", "a");
    assert_eq!(code, 0, "{first:#}");
    assert_eq!(names(&first["tests"]), set(ALL), "{first:#}");
    // Descriptions name the inputs but never store their values.
    for entry in fs::read_dir(p.root().join(".sieve/contexts")).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path()).unwrap();
        assert!(!text.contains("commit-one-sha"), "{text}");
        assert!(text.contains("property:sample.mode"), "{text}");
        assert!(!text.contains("property:jgitver."), "{text}");
        assert!(!text.contains("property:build.number"), "{text}");
    }

    // A new commit SHA and build number keep every record.
    let calculator = "src/main/java/example/Calculator.java";
    p.edit(
        calculator,
        "return a + b;",
        "int sum = a + b;\n        return sum;",
    );
    let (code, next, _) = run("commit-two-sha", "2", "a");
    assert_eq!(code, 0, "{next:#}");
    assert_eq!(names(&next["tests"]), set(&["AdditionTest"]), "{next:#}");

    // Other properties still invalidate records, and the reason names them.
    p.edit(calculator, "return sum;", "return a + b;");
    let (code, changed, _) = run("commit-two-sha", "2", "b");
    assert_eq!(code, 0, "{changed:#}");
    assert_eq!(names(&changed["tests"]), set(ALL), "{changed:#}");
    assert_eq!(
        changed["reasons"]["example.FormatterTest"],
        "Invocation, JVM properties or declared environment changed: sample.mode"
    );
}

/// Builds `<dir>/<name>-<version>.jar` holding `<name>.Api.version()`, which returns the version.
fn build_jar(dir: &Path, name: &str, version: &str) -> PathBuf {
    let tool = |name: &str| match std::env::var_os("JAVA_HOME") {
        Some(home) => Path::new(&home).join("bin").join(name),
        None => PathBuf::from(name),
    };
    let src = dir.join(format!("{name}-{version}-src"));
    let classes = dir.join(format!("{name}-{version}-classes"));
    write(
        &src,
        &format!("{name}/Api.java"),
        format!(
            "package {name};\n\npublic class Api {{\n    public static String version() {{\n        return \"{version}\";\n    }}\n}}\n"
        ),
    );
    fs::create_dir_all(&classes).unwrap();
    let status = Command::new(tool("javac"))
        .args(["-d", classes.to_str().unwrap()])
        .arg(src.join(name).join("Api.java"))
        .status()
        .unwrap();
    assert!(status.success(), "javac");
    let jar = dir.join(format!("{name}-{version}.jar"));
    let status = Command::new(tool("jar"))
        .args([
            "cf",
            jar.to_str().unwrap(),
            "-C",
            classes.to_str().unwrap(),
            ".",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "jar");
    jar
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn dependency_bumps_rerun_the_tests_that_used_the_bumped_jar() {
    let p = Project::new();
    // Jars outside the workspace, as a repository would hold them.
    let libs = p.temp.path().join("libs");
    let lib = build_jar(&libs, "lib", "1.0");
    let dependency = |name: &str, jar: &Path| {
        format!(
            "    <dependency>\n      <groupId>example</groupId>\n      <artifactId>{name}</artifactId>\n      <version>0</version>\n      <scope>system</scope>\n      <systemPath>{}</systemPath>\n    </dependency>\n",
            jar.display()
        )
    };
    p.edit(
        "pom.xml",
        "  <dependencies>\n",
        &format!("  <dependencies>\n{}", dependency("lib", &lib)),
    );
    write(
        &p.root(),
        "src/test/java/example/LibTest.java",
        "package example;\n\nclass LibTest {\n    @org.junit.jupiter.api.Test\n    void versioned() {\n        org.junit.jupiter.api.Assertions.assertTrue(lib.Api.version().startsWith(\"1.\"));\n    }\n}\n",
    );
    // Constructed by every full context, so each of them ran the library.
    write(
        &p.root(),
        "src/main/java/example/LibInfo.java",
        "package example;\n\n@org.springframework.stereotype.Component\npublic class LibInfo {\n    final String version;\n\n    LibInfo() {\n        version = lib.Api.version();\n    }\n}\n",
    );
    let all = with(ALL, &["LibTest"]);
    p.expect("first run", &all);

    // A build-input edit that leaves the class path alone reruns nothing.
    p.edit(
        "pom.xml",
        "<artifactId>records-fixture</artifactId>",
        "<!-- note -->\n  <artifactId>records-fixture</artifactId>",
    );
    let selection = p.expect("build input edit without dependency change", &[]);
    assert!(selection["reason"].as_str().unwrap().contains("clean"));

    // A bump reruns the test that called the library and the contexts that constructed it.
    let bumped = build_jar(&libs, "lib", "1.1");
    p.edit("pom.xml", lib.to_str().unwrap(), bumped.to_str().unwrap());
    let selection = p.expect("dependency bump", &with(BOOT, &["LibTest"]));
    assert_eq!(
        selection["reasons"]["example.LibTest"],
        "Changed dependency: lib"
    );
    assert_eq!(
        selection["reasons"]["example.GreetingTest"],
        "Changed dependency: lib"
    );
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Unchanged test record"
    );

    // An added artifact is not a bump: anything may react to a new class path entry.
    let other = build_jar(&libs, "other", "1.0");
    p.edit(
        "pom.xml",
        "  <dependencies>\n",
        &format!("  <dependencies>\n{}", dependency("other", &other)),
    );
    let selection = p.expect("added dependency", &all);
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Build input changed: dependencies added or removed: +other"
    );

    // A test-JVM flag is a build-input edit the class path cannot show.
    p.edit(
        "pom.xml",
        "-XX:TieredStopAtLevel=1</argLine>",
        "-XX:TieredStopAtLevel=1 -Xss2m</argLine>",
    );
    let selection = p.expect("jvm argument", &all);
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Invocation, JVM properties or declared environment changed: jvm:arguments"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn republished_jars_rerun_their_users_without_a_build_file_change() {
    let p = Project::new();
    let libs = p.temp.path().join("libs");
    let lib = build_jar(&libs, "lib", "1.0");
    p.edit(
        "pom.xml",
        "  <dependencies>\n",
        &format!(
            "  <dependencies>\n    <dependency>\n      <groupId>example</groupId>\n      <artifactId>lib</artifactId>\n      <version>0</version>\n      <scope>system</scope>\n      <systemPath>{}</systemPath>\n    </dependency>\n",
            lib.display()
        ),
    );
    write(
        &p.root(),
        "src/test/java/example/LibTest.java",
        "package example;\n\nclass LibTest {\n    @org.junit.jupiter.api.Test\n    void versioned() {\n        org.junit.jupiter.api.Assertions.assertEquals(\"1.0\", lib.Api.version());\n    }\n}\n",
    );
    p.expect("first run", &with(ALL, &["LibTest"]));
    let (code, selection, starts) = p.run(&[]);
    assert_eq!((code, starts), (0, 0), "unchanged: {selection:#}");
    // A SNAPSHOT republished at the same path: no build file changes, the jar does.
    let republished = build_jar(&libs, "lib", "2.0");
    fs::copy(&republished, &lib).unwrap();
    let (code, selection, starts) = p.run(&[]);
    assert_eq!(
        starts, 1,
        "the no-build shortcut must notice the jar: {selection:#}"
    );
    assert_ne!(code, 0, "LibTest must run and fail: {selection:#}");
    assert!(
        names(&selection["tests"]).contains("LibTest"),
        "{selection:#}"
    );
    assert_eq!(
        selection["reasons"]["example.LibTest"],
        "Changed dependency: lib"
    );
    assert_eq!(
        selection["reasons"]["example.FormatterTest"],
        "Unchanged test record"
    );
}

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn scanning_tests_rerun_when_a_class_appears() {
    let p = Project::new();
    write(
        &p.root(),
        "src/test/java/example/ServiceCountTest.java",
        "package example;\n\nimport org.springframework.context.annotation.ClassPathScanningCandidateComponentProvider;\nimport org.springframework.core.type.filter.AnnotationTypeFilter;\n\nclass ServiceCountTest {\n    @org.junit.jupiter.api.Test\n    void onlyOneService() {\n        var scanner = new ClassPathScanningCandidateComponentProvider(false);\n        scanner.addIncludeFilter(new AnnotationTypeFilter(org.springframework.stereotype.Service.class));\n        org.junit.jupiter.api.Assertions.assertEquals(1, scanner.findCandidateComponents(\"example\").size());\n    }\n}\n",
    );
    p.expect("first run", &with(ALL, &["ServiceCountTest"]));
    // A new service no test runs: only the scanner can see it, and it must rerun and fail.
    write(
        &p.root(),
        "src/main/java/example/AuditService.java",
        "package example;\n\n@org.springframework.stereotype.Service\nclass AuditService {}\n",
    );
    let (code, selection, _) = p.run(&[]);
    assert_ne!(code, 0, "{selection:#}");
    assert_eq!(
        selection["reasons"]["example.ServiceCountTest"],
        "Finds classes by scanning; runs on every change"
    );
}

/// Dependabot-style bumps in `projects/version-bump`, each as `(file, from, to)`: commons-lang3,
/// Jackson (with its transitive core and annotations), test-scoped AssertJ, and the JUnit BOM.
fn version_bumps_rerun_only_the_tests_that_ran_the_library(
    p: Project,
    bumps: [(&str, &str, &str); 4],
) {
    let bump = |i: usize| {
        let (file, from, to) = bumps[i];
        p.edit(file, from, to);
    };
    let all = ["MoneyTest", "OrderJsonTest", "ReceiptTest", "SlugTest"];
    p.expect("first run", &all);

    // Receipt reaches commons-lang3 only through Slug, which static references show as well.
    bump(0);
    let selection = p.expect("commons-lang3 bump", &["ReceiptTest", "SlugTest"]);
    assert_eq!(
        selection["reasons"]["example.ReceiptTest"],
        "Changed dependency: commons-lang3"
    );
    assert_eq!(
        selection["reasons"]["example.MoneyTest"],
        "Unchanged test record"
    );

    // Records now hold the new jar, so Slug and Receipt stay out. A bump that moves
    // transitive artifacts along names one of them.
    bump(1);
    let selection = p.expect("jackson bump", &["OrderJsonTest"]);
    let reason = selection["reasons"]["example.OrderJsonTest"]
        .as_str()
        .unwrap();
    assert!(
        reason.starts_with("Changed dependency: jackson-"),
        "{reason}"
    );

    bump(2);
    let selection = p.expect("test-scoped assertj bump", &["MoneyTest"]);
    assert_eq!(
        selection["reasons"]["example.MoneyTest"],
        "Changed dependency: assertj-core"
    );

    // Every test ran JUnit.
    bump(3);
    p.expect("junit bump", &all);
}

#[test]
#[ignore = "requires a Java 17+ JDK and Maven with the fixture's dependencies"]
fn maven_version_bumps_rerun_only_the_tests_that_ran_the_library() {
    version_bumps_rerun_only_the_tests_that_ran_the_library(
        Project::of("projects/version-bump"),
        [
            (
                "pom.xml",
                "<commons-lang3.version>3.17.0",
                "<commons-lang3.version>3.18.0",
            ),
            (
                "pom.xml",
                "<jackson.version>2.19.0",
                "<jackson.version>2.19.2",
            ),
            (
                "pom.xml",
                "<version>3.27.4</version>",
                "<version>3.27.7</version>",
            ),
            (
                "pom.xml",
                "<version>5.14.3</version>",
                "<version>5.14.4</version>",
            ),
        ],
    );
}

#[test]
#[ignore = "requires a Java 17+ JDK and Gradle 8.14+ on PATH (or IMPACT_GRADLE)"]
fn gradle_version_bumps_rerun_only_the_tests_that_ran_the_library() {
    version_bumps_rerun_only_the_tests_that_ran_the_library(
        Project::gradle("projects/version-bump"),
        [
            (
                "build.gradle",
                "commons-lang3:3.17.0",
                "commons-lang3:3.18.0",
            ),
            (
                "build.gradle",
                "jackson-databind:2.19.0",
                "jackson-databind:2.19.2",
            ),
            ("build.gradle", "assertj-core:3.27.4", "assertj-core:3.27.7"),
            ("build.gradle", "junit-bom:5.14.3", "junit-bom:5.14.4"),
        ],
    );
}

/// What a CI cache keeps between runs: records and their evidence, never run state.
const CACHED: &[&str] = &[
    "records",
    "snapshots",
    "settings",
    "contexts",
    "classpaths",
    "timings.json",
    "shared.json",
];

#[test]
#[ignore = "requires a Java 21+ JDK and Maven with the fixture's dependencies"]
fn ci_records_hold_in_another_checkout_with_other_tool_locations() {
    // The default branch records every test.
    let main = Project::new();
    let (code, full, _) = main.run_with(&["--ci", "--full"], &[]);
    assert_eq!(code, 0, "{full:#}");
    assert_eq!(names(&full["tests"]), set(ALL), "{full:#}");

    // A pull request runs in a fresh checkout at another path, through another Maven
    // wrapper, with another PATH, and restores only the cached records.
    let pull = Project::new();
    assert_ne!(pull.root(), main.root());
    pull.restore(&main);
    pull.edit(
        "src/main/java/example/Calculator.java",
        "return a + b;",
        "int sum = a + b;\n        return sum;",
    );
    let path = format!(
        "{}:{}",
        pull.root().join("not-a-tool-dir").display(),
        std::env::var("PATH").unwrap()
    );
    let (code, selected, _) = pull.run_in(&[("PATH", &path)], &["--ci"], &[]);
    assert_eq!(code, 0, "{selected:#}");
    assert_eq!(
        names(&selected["tests"]),
        set(&["AdditionTest"]),
        "{selected:#}"
    );
    assert_eq!(
        selected["reasons"]["example.FormatterTest"],
        "Unchanged test record"
    );
    let summary = &selected["summary"];
    assert_eq!(summary["classes_total"], ALL.len(), "{summary:#}");
    assert!(
        summary["saved_seconds"].as_f64().unwrap() > 0.0,
        "{summary:#}"
    );

    // It selects without recording: only a full run refreshes the shared records.
    let stored = |project: &Project, test: &str| -> Value {
        let path = format!(".sieve/records/example.{test}.json");
        serde_json::from_slice(&fs::read(project.root().join(path)).unwrap()).unwrap()
    };
    for test in ["AdditionTest", "FormatterTest"] {
        assert_eq!(stored(&pull, test), stored(&main, test), "{test}");
    }
    let reason = selected["reason"].as_str().unwrap();
    assert!(reason.contains("records left as restored"), "{reason}");
    // A failure is remembered, so that undoing the edit does not hide it.
    pull.edit(
        "src/main/java/example/Calculator.java",
        "return sum;",
        "return sum + 1;",
    );
    let (code, red, _) = pull.run_in(&[("PATH", &path)], &["--ci"], &[]);
    assert_eq!(code, 1, "{red:#}");
    assert_eq!(names(&red["tests"]), set(&["AdditionTest"]), "{red:#}");
    assert_eq!(stored(&pull, "AdditionTest")["passed"], false);
    pull.edit(
        "src/main/java/example/Calculator.java",
        "int sum = a + b;\n        return sum + 1;",
        "return a + b;",
    );
    let (code, green, _) = pull.run_in(&[("PATH", &path)], &["--ci"], &[]);
    assert_eq!(code, 0, "{green:#}");
    assert_eq!(names(&green["tests"]), set(&["AdditionTest"]), "{green:#}");
    assert_eq!(green["reasons"]["example.AdditionTest"], "Failed last time");

    // Without --ci the same records name the machine-specific inputs that differ.
    let local = Project::new();
    for name in ["records", "contexts"] {
        copy(
            &main.root().join(".sieve").join(name),
            &local.root().join(".sieve").join(name),
        );
    }
    let (code, rerun, _) = local.run(&[]);
    assert_eq!(code, 0, "{rerun:#}");
    assert_eq!(names(&rerun["tests"]), set(ALL), "{rerun:#}");
    let reason = rerun["reasons"]["example.FormatterTest"].as_str().unwrap();
    assert!(reason.starts_with("Invocation, JVM properties"), "{reason}");
}
