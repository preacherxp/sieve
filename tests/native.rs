mod support;
use serde_json::{json, Value};
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use support::*;

#[path = "support/sample_projects.rs"]
mod sample_projects;

fn tools() -> Vec<(&'static str, String)> {
    let requested = std::env::var("IMPACT_TOOL").unwrap_or_else(|_| "both".into());
    assert!(["both", "maven", "gradle"].contains(&requested.as_str()));
    ["maven", "gradle"]
        .into_iter()
        .filter(|tool| requested == "both" || requested == *tool)
        .map(|tool| {
            (
                tool,
                std::env::var(format!("IMPACT_{}", tool.to_uppercase()))
                    .unwrap_or_else(|_| if tool == "maven" { "mvn" } else { "gradle" }.into()),
            )
        })
        .collect()
}

fn checked(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn reports(root: &Path, tool: &str) -> Value {
    success(&[
        "fixtures",
        "reports",
        "--tool",
        tool,
        "--workspace",
        root.to_str().unwrap(),
    ])
}

fn run(root: &Path, executable: &str, full: bool, extra: &[&str]) -> Output {
    let mut args = vec![
        "run",
        "--workspace",
        root.to_str().unwrap(),
        "--executable",
        executable,
    ];
    args.extend(if full {
        vec!["--full"]
    } else {
        vec!["--base", "HEAD"]
    });
    args.push("--");
    args.extend(extra);
    cli(&args)
}

fn graph(root: &Path, tool: &str) {
    let modules = [
        "provider",
        "left",
        "right",
        "testkit",
        "consumer",
        "app",
        "unrelated",
    ];
    write(
        root,
        ".gitignore",
        "**/target/\n**/build/\n**/.gradle/\n**/.kotlin/\n",
    );
    if tool == "maven" {
        write(
            root,
            "pom.xml",
            format!(
                r#"<project><modelVersion>4.0.0</modelVersion><groupId>example</groupId><artifactId>graph</artifactId><version>1</version><packaging>pom</packaging>
<properties><maven.compiler.release>17</maven.compiler.release><edge.group>example</edge.group></properties>
<modules>{}</modules><dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><version>5.11.4</version><scope>test</scope></dependency></dependencies>
<build><plugins>
<plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-compiler-plugin</artifactId><version>3.13.0</version></plugin>
<plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-surefire-plugin</artifactId><version>3.5.2</version><configuration><skipTests>false</skipTests></configuration></plugin>
<plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-failsafe-plugin</artifactId><version>3.5.2</version><executions><execution><goals><goal>integration-test</goal><goal>verify</goal></goals></execution></executions></plugin>
</plugins></build></project>"#,
                modules
                    .iter()
                    .map(|m| format!("<module>{m}</module>"))
                    .collect::<String>()
            ),
        );
        for module in modules {
            let edges: &[(&str, &str)] = match module {
                "left" | "right" => &[("provider", "runtime")],
                "consumer" => &[
                    ("left", "compile"),
                    ("right", "compile"),
                    ("testkit", "test"),
                ],
                "app" => &[("consumer", "compile")],
                _ => &[],
            };
            let dependencies = edges.iter().map(|(dep, scope)| format!("<dependency><groupId>${{edge.group}}</groupId><artifactId>{dep}</artifactId><version>1</version><scope>{scope}</scope>{}</dependency>", if *dep == "testkit" { "<type>test-jar</type><classifier>tests</classifier>" } else { "" })).collect::<String>();
            let dependencies = if matches!(module, "left" | "right") {
                format!("<profiles><profile><id>runtime-edge</id><activation><activeByDefault>true</activeByDefault></activation><dependencies>{dependencies}</dependencies></profile></profiles>")
            } else {
                format!("<dependencies>{dependencies}</dependencies>")
            };
            let build = if module == "testkit" {
                "<build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-jar-plugin</artifactId><version>3.4.2</version><executions><execution><goals><goal>test-jar</goal></goals></execution></executions></plugin></plugins></build>"
            } else {
                ""
            };
            write(root, &format!("{module}/pom.xml"), format!("<project><modelVersion>4.0.0</modelVersion><parent><groupId>example</groupId><artifactId>graph</artifactId><version>1</version></parent><artifactId>{module}</artifactId>{dependencies}{build}</project>"));
        }
    } else {
        write(root, "settings.gradle", "rootProject.name = 'graph'\ninclude 'provider', 'left', 'right', 'testkit', 'consumer', 'app', 'unrelated'\n");
        write(
            root,
            "build.gradle",
            r#"
plugins { id 'java' }
allprojects {
    apply plugin: 'java'
    group = 'example'; version = '1'
    repositories { mavenCentral() }
    dependencies {
        testImplementation 'org.junit.jupiter:junit-jupiter:5.11.4'
        testRuntimeOnly 'org.junit.platform:junit-platform-launcher:1.11.4'
    }
    tasks.withType(Test).configureEach {
        useJUnitPlatform()
        ignoreFailures = providers.gradleProperty('fixtureIgnoreFailures').map { it.toBoolean() }.getOrElse(false)
    }
    test { exclude '**/*IT.class' }
}
project(':left') { dependencies { runtimeOnly project(':provider') } }
project(':right') { dependencies { runtimeOnly project(':provider') } }
project(':testkit') { apply plugin: 'java-test-fixtures' }
project(':consumer') {
    dependencies {
        implementation project(':left'); implementation project(':right')
        testImplementation testFixtures(project(':testkit'))
    }
    tasks.register('smokeTest', Test) {
        testClassesDirs = sourceSets.test.output.classesDirs
        classpath = sourceSets.test.runtimeClasspath
        include '**/*IT.class'
    }
    check.dependsOn smokeTest
}
project(':app') { dependencies { implementation project(':consumer') } }
dependencies { implementation project(':app') }
check.dependsOn subprojects.collect { it.tasks.named('check') }
"#,
        );
        write(root, "src/test/java/example/RootTest.java", "package example; import org.junit.jupiter.api.Test; import static org.junit.jupiter.api.Assertions.*; class RootTest { @Test void works() throws Exception { assertEquals(2, App.value()); } }");
    }
    for (module, class, body, expected) in [
        ("provider", "Provider", "return 1;", 1),
        ("left", "Left", "return (Integer) Class.forName(\"example.Provider\").getMethod(\"value\").invoke(null);", 1),
        ("right", "Right", "java.util.Properties p = new java.util.Properties(); try (var in = Right.class.getResourceAsStream(\"/provider.properties\")) { p.load(in); } return Integer.parseInt(p.getProperty(\"value\"));", 1),
        ("consumer", "Consumer", "return Left.value() + Right.value();", 2),
        ("app", "App", "return Consumer.value();", 2),
        ("testkit", "Testkit", "return 1;", 1),
        ("unrelated", "Unrelated", "return 1;", 1),
    ] {
        write(root, &format!("{module}/src/main/java/example/{class}.java"), format!("package example; public class {class} {{ public static int value() throws Exception {{ {body} }} }}"));
        let extra = if module == "consumer" || module == "testkit" { "assertEquals(1, FixtureValue.value());" } else { "" };
        write(root, &format!("{module}/src/test/java/example/{class}Test.java"), format!("package example; import org.junit.jupiter.api.Test; import static org.junit.jupiter.api.Assertions.*; class {class}Test {{ @Test void works() throws Exception {{ assertEquals({expected}, {class}.value()); {extra} }} }}"));
    }
    write(
        root,
        "provider/src/main/resources/provider.properties",
        "value=1\n",
    );
    let fixtures = if tool == "maven" {
        "test"
    } else {
        "testFixtures"
    };
    write(
        root,
        &format!("testkit/src/{fixtures}/java/example/FixtureValue.java"),
        "package example; public class FixtureValue { public static int value() { return 1; } }",
    );
    write(root, "consumer/src/test/java/example/ConsumerIT.java", "package example; import org.junit.jupiter.api.Test; import static org.junit.jupiter.api.Assertions.*; class ConsumerIT { @Test void integrates() throws Exception { assertEquals(2, Consumer.value()); } }");
}

#[test]
#[ignore = "requires Java 17 and Maven/Gradle; run by fixture CI"]
fn native_graph_runtime_resources_test_artifacts_and_failures() {
    // DEP-02..08, BUILD-01/02/06..08, RUN-01..03: use the real model and real reports.
    for (tool, executable) in tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        graph(root, tool);
        success(&[
            "init",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            &executable,
        ]);
        let config: Value =
            serde_json::from_slice(&fs::read(root.join("impact.json")).unwrap()).unwrap();
        for (module, deps) in [
            ("provider", json!([])),
            ("left", json!(["provider"])),
            ("right", json!(["provider"])),
            ("consumer", json!(["left", "right", "testkit"])),
            ("app", json!(["consumer"])),
        ] {
            assert_eq!(config["modules"][module], deps, "{tool}: {config}");
        }
        if tool == "gradle" {
            assert_eq!(config["modules"]["."], json!(["app"]));
        }
        // Maven's consumer uses testkit's test-jar; Gradle's uses test fixtures, not `src/test`.
        let shared = if tool == "maven" {
            json!(["testkit"])
        } else {
            json!([])
        };
        assert_eq!(config["shared_tests"], shared, "{tool}: {config}");
        git(root.to_str().unwrap(), &["init", "-q"]);
        commit(root, "installed graph");
        // Nothing uses the provider's tests: a test-only edit stays in its module.
        let provider_test = "provider/src/test/java/example/ProviderTest.java";
        let original = fs::read_to_string(root.join(provider_test)).unwrap();
        write(root, provider_test, format!("{original}\n// test only\n"));
        assert_eq!(
            select(root.to_str().unwrap(), "HEAD")["modules"],
            json!(["provider"]),
            "{tool}"
        );
        write(root, provider_test, original);
        let native_args = if tool == "maven" {
            vec!["-B", "-ntp", "clean", "verify"]
        } else {
            vec!["--console=plain", "clean", "check"]
        };
        checked(
            Command::new(&executable)
                .current_dir(root)
                .args(native_args)
                .output()
                .unwrap(),
        );
        assert_eq!(
            reports(root, tool)["cases"],
            if tool == "maven" { 8 } else { 9 }
        );
        let ignore = if tool == "maven" {
            "-Dmaven.test.failure.ignore=true"
        } else {
            "-PfixtureIgnoreFailures=true"
        };
        for (path, before, after, affected) in [
            (
                "provider/src/main/java/example/Provider.java".to_owned(),
                "return 1;",
                "return 2;",
                vec!["app", "consumer", "left", "provider", "right"],
            ),
            (
                "provider/src/main/resources/provider.properties".to_owned(),
                "value=1",
                "value=2",
                vec!["app", "consumer", "left", "provider", "right"],
            ),
            (
                format!(
                    "testkit/src/{}/java/example/FixtureValue.java",
                    if tool == "maven" {
                        "test"
                    } else {
                        "testFixtures"
                    }
                ),
                "return 1;",
                "return 2;",
                vec!["app", "consumer", "testkit"],
            ),
        ] {
            let original = fs::read_to_string(root.join(&path)).unwrap();
            write(root, &path, original.replace(before, after));
            let mut affected = affected;
            if tool == "gradle" {
                affected.insert(0, ".");
            }
            assert_eq!(
                select(root.to_str().unwrap(), "HEAD")["modules"],
                json!(affected)
            );
            assert!(
                !run(root, &executable, false, &[]).status.success(),
                "{tool}: must propagate assertion failure"
            );
            checked(run(root, &executable, false, &[ignore]));
            let actual = reports(root, tool);
            assert!(!actual["failed"].as_array().unwrap().is_empty(), "{actual}");
            assert!(actual["errors"].as_array().unwrap().is_empty(), "{actual}");
            let executed: std::collections::BTreeSet<_> = actual["executed"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().split(':').next().unwrap())
                .collect();
            assert_eq!(executed, affected.into_iter().collect(), "{actual}");
            write(root, &path, original);
        }
        // The consumer needs the excluded testkit's test JAR / Gradle test fixtures.
        let consumer = "consumer/src/main/java/example/Consumer.java";
        let original = fs::read_to_string(root.join(consumer)).unwrap();
        write(
            root,
            consumer,
            format!("{original}\n// only the consumer changed\n"),
        );
        checked(run(root, &executable, false, &[]));
        let actual = reports(root, tool);
        assert_eq!(actual["cases"], if tool == "maven" { 3 } else { 4 });
        if tool == "maven" {
            assert!(root.join("testkit/target/testkit-1-tests.jar").exists());
        }
        write(root, consumer, &original);
        write(root, "README.md", "docs");
        assert_eq!(select(root.to_str().unwrap(), "HEAD")["mode"], "NONE");
        checked(run(root, &executable, false, &[]));
        assert_eq!(
            reports(root, tool)["cases"],
            0,
            "stale reports survived clean"
        );
        fs::remove_file(root.join("README.md")).unwrap();
        write(root, consumer, "not valid Java");
        assert!(!run(root, &executable, false, &[]).status.success());
        write(root, consumer, original);
        // A committed build edit that keeps the graph still selects, once the build confirms it.
        let build = if tool == "maven" {
            "unrelated/pom.xml"
        } else {
            "build.gradle"
        };
        let original = fs::read_to_string(root.join(build)).unwrap();
        let comment = if tool == "maven" {
            "<!-- reviewed -->"
        } else {
            "// reviewed"
        };
        write(root, build, format!("{original}\n{comment}\n"));
        commit(root, "build edit that keeps the graph");
        write(root, "provider/src/main/resources/next", "graph kept");
        let kept = success(&[
            "select",
            "--workspace",
            root.to_str().unwrap(),
            "--base",
            "HEAD",
            "--executable",
            &executable,
        ]);
        assert_eq!(kept["mode"], "MODULES", "{tool}: {kept}");
        assert!(
            kept["reason"].as_str().unwrap().contains("refresh"),
            "{kept}"
        );
        // A committed change to the native graph cannot silently reuse the old graph.
        let build = if tool == "maven" {
            "unrelated/pom.xml"
        } else {
            "build.gradle"
        };
        let original = fs::read_to_string(root.join(build)).unwrap();
        let changed = if tool == "maven" {
            original.replace("<dependencies>", "<dependencies><dependency><groupId>example</groupId><artifactId>provider</artifactId><version>1</version><scope>runtime</scope></dependency>")
        } else {
            format!("{original}\nproject(':unrelated') {{ dependencies {{ runtimeOnly project(':provider') }} }}\n")
        };
        write(root, build, changed);
        commit(root, "new runtime edge without refreshed graph");
        write(root, "provider/src/main/resources/next", "change");
        assert_eq!(select(root.to_str().unwrap(), "HEAD")["mode"], "ALL");
        success(&[
            "refresh",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            &executable,
        ]);
        let updated: Value =
            serde_json::from_slice(&fs::read(root.join("impact.json")).unwrap()).unwrap();
        assert_eq!(updated["modules"]["unrelated"], json!(["provider"]));
        commit(root, "refresh graph");
        write(root, "provider/src/main/resources/next", "another change");
        assert!(select(root.to_str().unwrap(), "HEAD")["modules"]
            .as_array()
            .unwrap()
            .contains(&json!("unrelated")));
        checked(run(root, &executable, true, &[]));
        // Offline dependency failure and native cycle rejection must never pass.
        let root_build = if tool == "maven" {
            "pom.xml"
        } else {
            "build.gradle"
        };
        let original = fs::read_to_string(root.join(root_build)).unwrap();
        let broken = if tool == "maven" {
            original.replacen("<dependencies>", "<dependencies><dependency><groupId>invalid.sieve.fixture</groupId><artifactId>absent</artifactId><version>0</version></dependency>", 1)
        } else {
            format!("{original}\nallprojects {{ dependencies {{ implementation 'invalid.sieve.fixture:absent:0' }} }}")
        };
        write(root, root_build, broken);
        assert!(!run(root, &executable, true, &["--offline"])
            .status
            .success());
        write(root, root_build, original);
        let cycle_build = if tool == "maven" {
            "provider/pom.xml"
        } else {
            "build.gradle"
        };
        let original = fs::read_to_string(root.join(cycle_build)).unwrap();
        let cyclic = if tool == "maven" {
            original.replace("<dependencies>", "<dependencies><dependency><groupId>example</groupId><artifactId>app</artifactId><version>1</version></dependency>")
        } else {
            format!("{original}\nproject(':provider') {{ dependencies {{ implementation project(':app') }} }}\nproject(':left') {{ dependencies {{ implementation project(':provider') }} }}")
        };
        write(root, cycle_build, cyclic);
        let output = run(root, &executable, true, &[]);
        assert!(
            !output.status.success(),
            "{tool}: native compile cycle unexpectedly succeeded: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        write(root, cycle_build, original);
        let missing_jdk = Command::new(BIN)
            .args([
                "run",
                "--workspace",
                root.to_str().unwrap(),
                "--full",
                "--executable",
                &executable,
            ])
            .env("JAVA_HOME", root.join("missing-jdk"))
            .output()
            .unwrap();
        assert!(!missing_jdk.status.success());
    }
}

#[test]
#[ignore = "requires Docker, Java 17 and Maven; run by container CI"]
fn selected_containers_start_only_for_affected_modules() {
    let service = std::env::var("IMPACT_SERVICE").unwrap_or_else(|_| "Redis".into());
    let (variable, image) = match service.as_str() {
        "Kafka" => ("kafka", "apache/kafka:3.9.2"),
        "Redis" => ("redis", "redis:7.2.16-alpine"),
        "MongoDB" => ("mongo", "mongo:7.0.43"),
        "PostgreSQL" => ("postgres", "postgres:17-alpine"),
        "MySQL" => ("mysql", "mysql:8.4"),
        "RabbitMQ" => ("rabbit", "rabbitmq:4.1-alpine"),
        _ => panic!("Unsupported container service: {service}"),
    };
    let executable = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let pom = fs::read_to_string(Path::new(ROOT).join("projects/containers/pom.xml")).unwrap();
    write(root, "pom.xml", pom.replace("<artifactId>container-fixtures</artifactId>", "<artifactId>container-fixtures</artifactId><packaging>pom</packaging><modules><module>provider</module><module>service</module><module>independent</module></modules>"));
    for module in ["provider", "service", "independent"] {
        let dependency = if module == "service" {
            "<dependencies><dependency><groupId>example</groupId><artifactId>provider</artifactId><version>1.0-SNAPSHOT</version></dependency></dependencies>"
        } else {
            ""
        };
        write(root, &format!("{module}/pom.xml"), format!("<project><modelVersion>4.0.0</modelVersion><parent><groupId>example</groupId><artifactId>container-fixtures</artifactId><version>1.0-SNAPSHOT</version></parent><artifactId>{module}</artifactId>{dependency}</project>"));
    }
    write(root, ".gitignore", "**/target/\n");
    let provider = "provider/src/main/java/example/Provider.java";
    let code = "package example; public class Provider { public static int value() { return 1; } }";
    write(root, provider, code);
    write(root, "independent/src/test/java/example/IndependentTest.java", "package example; class IndependentTest { @org.junit.jupiter.api.Test void works() { org.junit.jupiter.api.Assertions.assertTrue(true); } }");
    let original = fs::read_to_string(Path::new(ROOT).join(format!(
        "projects/containers/src/test/java/example/{service}Test.java"
    )))
    .unwrap();
    // Record an attempt before startup, plus the real container ID after startup.
    // Both observation files are ignored so they cannot affect selection.
    let marker = temp.path().join("starts");
    let ids = temp.path().join("ids");
    let java_path = |p: &Path| serde_json::to_string(p.to_str().unwrap()).unwrap();
    let instrumented = original.replace(&format!("{variable}.start();"), &format!(r#"
org.junit.jupiter.api.Assertions.assertDoesNotThrow(() -> java.nio.file.Files.writeString(java.nio.file.Path.of({}), "start\n", java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND));
{variable}.start();
org.junit.jupiter.api.Assertions.assertDoesNotThrow(() -> java.nio.file.Files.writeString(java.nio.file.Path.of({}), {variable}.getContainerId() + "\n", java.nio.file.StandardOpenOption.CREATE, java.nio.file.StandardOpenOption.APPEND));
org.junit.jupiter.api.Assertions.assertEquals(1, Provider.value());
"#, java_path(&marker), java_path(&ids)));
    assert_ne!(instrumented, original);
    write(
        root,
        &format!("service/src/test/java/example/{service}Test.java"),
        &instrumented,
    );
    // Markers are ignored observations, never build inputs.
    write(root, ".gitignore", "**/target/\n/starts\n/ids\n");
    success(&[
        "init",
        "--workspace",
        root.to_str().unwrap(),
        "--executable",
        &executable,
    ]);
    git(root.to_str().unwrap(), &["init", "-q"]);
    commit(root, "container graph");
    checked(run(root, &executable, true, &[]));
    assert_eq!(reports(root, "maven")["cases"], 2);
    assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 1);
    write(root, "independent/src/main/resources/change", "independent");
    assert_eq!(
        select(root.to_str().unwrap(), "HEAD")["modules"],
        json!(["independent"])
    );
    checked(run(root, &executable, false, &[]));
    assert_eq!(reports(root, "maven")["cases"], 1);
    assert_eq!(
        fs::read_to_string(&marker).unwrap().lines().count(),
        1,
        "excluded container attempted startup"
    );
    fs::remove_file(root.join("independent/src/main/resources/change")).unwrap();
    write(root, provider, code.replace("return 1", "return 2"));
    assert_eq!(
        select(root.to_str().unwrap(), "HEAD")["modules"],
        json!(["provider", "service"])
    );
    assert!(!run(root, &executable, false, &[]).status.success());
    let actual = reports(root, "maven");
    assert_eq!(
        actual["failed"],
        json!([format!("service:unit:example.{service}Test")])
    );
    assert_eq!(actual["errors"], json!([]));
    write(root, provider, code);
    write(
        root,
        "service/src/test/resources/service.properties",
        "test=changed",
    );
    assert_eq!(
        select(root.to_str().unwrap(), "HEAD")["modules"],
        json!(["service"])
    );
    checked(run(root, &executable, false, &[]));
    assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 3);
    let build = fs::read_to_string(root.join("service/pom.xml")).unwrap();
    write(
        root,
        "service/pom.xml",
        // Build configuration beyond dependencies; a comment would change no model.
        build.replace(
            "</project>",
            "<description>image configuration changed</description></project>",
        ),
    );
    assert_eq!(select(root.to_str().unwrap(), "HEAD")["mode"], "ALL");
    write(root, "service/pom.xml", build);
    fs::remove_file(root.join("service/src/test/resources/service.properties")).unwrap();
    let service_test = format!("service/src/test/java/example/{service}Test.java");
    let label = format!("sieve-{}", root.file_name().unwrap().to_string_lossy());
    let missing_image = format!(
        "{}:sieve-nonexistent-fixture-tag",
        image.split_once(':').unwrap().0
    );
    let missing_image_test = instrumented.replace(image, &missing_image);
    assert_ne!(missing_image_test, instrumented);
    let mut broken = vec![("missing image", missing_image_test)];
    // MySQLContainer replaces custom wait strategies during startup.
    if service != "MySQL" {
        broken.push(("startup timeout", instrumented.replace(&format!("{variable}.start();"), &format!("{variable}.withLabel(\"sieve.fixture\", \"{label}\").waitingFor(org.testcontainers.containers.wait.strategy.Wait.forLogMessage(\"sieve-never-ready\\n\", 1)).withStartupTimeout(java.time.Duration.ofSeconds(2)); {variable}.start();"))));
    }
    for (failure, broken) in broken {
        write(root, &service_test, broken);
        let output = run(
            root,
            &executable,
            false,
            &["-Dpull.timeout=10", "-Dpull.pause.timeout=5"],
        );
        assert!(
            !output.status.success(),
            "{failure} returned success: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let actual = reports(root, "maven");
        assert_eq!(
            actual["errors"],
            json!([format!("service:unit:example.{service}Test")]),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let containers = Command::new("docker")
            .args([
                "ps",
                "-q",
                "--filter",
                &format!("label=sieve.fixture={label}"),
            ])
            .output()
            .unwrap();
        assert!(containers.status.success());
        assert!(
            containers.stdout.is_empty(),
            "failed startup left a running container"
        );
    }
    for id in fs::read_to_string(ids).unwrap().lines() {
        let inspected = Command::new("docker")
            .args(["inspect", "--format", "{{.State.Running}}", id])
            .output()
            .unwrap();
        assert!(
            !inspected.status.success()
                || String::from_utf8_lossy(&inspected.stdout).trim() == "false",
            "container survived scoped cleanup: {id}"
        );
    }
}

#[test]
#[ignore = "requires Java 17 and Gradle; run by fixture CI"]
fn native_gradle_setup_follows_shared_source_directories() {
    let executable = std::env::var("IMPACT_GRADLE").unwrap_or_else(|_| "gradle".into());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(
        root,
        "settings.gradle",
        "rootProject.name = 'shared'\ninclude 'common', 'app', 'fixtures'",
    );
    write(root, "build.gradle", "");
    for module in ["common", "fixtures"] {
        write(
            root,
            &format!("{module}/build.gradle"),
            "plugins { id 'java' }",
        );
    }
    // Neither directory is a declared dependency, but app compiles and reads their files.
    write(
        root,
        "app/build.gradle",
        "plugins { id 'java' }\n\
         sourceSets.main.java.srcDir(\"$rootDir/common/src/main/java\")\n\
         sourceSets.test.resources.srcDir(file('../fixtures/src/test/resources'))",
    );
    let result = cli(&[
        "init",
        "--workspace",
        root.to_str().unwrap(),
        "--executable",
        &executable,
    ]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(root.join("impact.json")).unwrap()).unwrap();
    assert_eq!(
        config["modules"],
        serde_json::json!({".": [], "app": ["common", "fixtures"], "common": [], "fixtures": []})
    );
}

#[test]
#[ignore = "requires Java 17 and Gradle; run by fixture CI"]
fn unsupported_gradle_layouts_fail_without_configuration() {
    let executable = std::env::var("IMPACT_GRADLE").unwrap_or_else(|_| "gradle".into());
    // Nested projects are supported when their directories match their paths (see
    // `native_nested_modules_build_by_directory`); other directories are not.
    for (settings, expected) in [
        (
            "include 'child'\nproject(':child').projectDir = file('elsewhere')",
            "match their project paths",
        ),
        (
            "include 'outer:inner'\nproject(':outer:inner').projectDir = file('elsewhere')",
            "match their project paths",
        ),
        ("includeBuild 'included'", "Composite builds"),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(
            root,
            "settings.gradle",
            format!("rootProject.name = 'unsupported'\n{settings}"),
        );
        write(root, "build.gradle", "plugins { id 'java' }");
        for dir in ["outer/inner", "elsewhere", "included"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        write(
            root,
            "included/settings.gradle",
            "rootProject.name = 'included'",
        );
        write(root, "included/build.gradle", "plugins { id 'java' }");
        let result = cli(&[
            "init",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            &executable,
        ]);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains(expected),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!root.join("impact.json").exists());
        assert_eq!(
            fs::read_to_string(root.join("build.gradle")).unwrap(),
            "plugins { id 'java' }"
        );
    }
    // Minimal local plugins exercise the real plugin-ID rejection without an Android SDK.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "settings.gradle", "rootProject.name = 'unsupported'");
    write(
        root,
        "buildSrc/build.gradle",
        "plugins { id 'java' }; dependencies { implementation gradleApi() }",
    );
    write(root, "buildSrc/src/main/java/Unsupported.java", "import org.gradle.api.*; public class Unsupported implements Plugin<Project> { public void apply(Project p) {} }");
    for plugin in [
        "com.android.application",
        "com.android.library",
        "org.jetbrains.kotlin.multiplatform",
    ] {
        write(
            root,
            &format!("buildSrc/src/main/resources/META-INF/gradle-plugins/{plugin}.properties"),
            "implementation-class=Unsupported",
        );
        write(
            root,
            "build.gradle",
            format!("plugins {{ id 'java'; id '{plugin}' }}"),
        );
        let result = cli(&[
            "init",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            &executable,
        ]);
        assert!(!result.status.success());
        assert!(
            String::from_utf8_lossy(&result.stderr).contains("not Android or multiplatform"),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(!root.join("impact.json").exists());
    }
}

#[test]
#[ignore = "requires Java 17 and Maven/Gradle; run by fixture CI"]
fn native_nested_modules_build_by_directory() {
    // A Maven module listed by path, one below a nested aggregator; Gradle `libs:core`.
    let junit = "<dependencies><dependency><groupId>org.junit.jupiter</groupId><artifactId>junit-jupiter</artifactId><version>5.11.4</version><scope>test</scope></dependency></dependencies>\
        <build><plugins><plugin><groupId>org.apache.maven.plugins</groupId><artifactId>maven-surefire-plugin</artifactId><version>3.5.2</version></plugin></plugins></build>";
    for (tool, executable) in tools() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        write(root, ".gitignore", "**/target/\n**/build/\n**/.gradle/\n");
        if tool == "maven" {
            write(root, "pom.xml", format!("<project><modelVersion>4.0.0</modelVersion><groupId>example</groupId><artifactId>nested</artifactId><version>1</version><packaging>pom</packaging>\
                <properties><maven.compiler.release>17</maven.compiler.release></properties><modules><module>libs/core</module><module>services</module></modules>{junit}</project>"));
            let parent = |path: &str| {
                format!("<parent><groupId>example</groupId><artifactId>nested</artifactId><version>1</version><relativePath>{path}</relativePath></parent>")
            };
            write(root, "services/pom.xml", format!("<project><modelVersion>4.0.0</modelVersion>{}<artifactId>services</artifactId><packaging>pom</packaging><modules><module>orders</module></modules></project>", parent("../pom.xml")));
            write(root, "libs/core/pom.xml", format!("<project><modelVersion>4.0.0</modelVersion>{}<artifactId>core</artifactId></project>", parent("../../pom.xml")));
            write(root, "services/orders/pom.xml", format!("<project><modelVersion>4.0.0</modelVersion>{}<artifactId>orders</artifactId>\
                <dependencies><dependency><groupId>example</groupId><artifactId>core</artifactId><version>1</version></dependency></dependencies></project>", parent("../../pom.xml")));
        } else {
            write(
                root,
                "settings.gradle",
                "rootProject.name = 'nested'\ninclude 'libs:core', 'services:orders'\n",
            );
            write(
                root,
                "build.gradle",
                r#"
configure([project(':libs:core'), project(':services:orders')]) {
    apply plugin: 'java'
    repositories { mavenCentral() }
    dependencies {
        testImplementation 'org.junit.jupiter:junit-jupiter:5.11.4'
        testRuntimeOnly 'org.junit.platform:junit-platform-launcher:1.11.4'
    }
    tasks.withType(Test).configureEach { useJUnitPlatform() }
}
project(':services:orders') { dependencies { implementation project(':libs:core') } }
"#,
            );
        }
        for (module, class, body) in [
            ("libs/core", "Core", "return 1;"),
            ("services/orders", "Orders", "return Core.value() + 1;"),
        ] {
            write(root, &format!("{module}/src/main/java/example/{class}.java"), format!("package example; public class {class} {{ public static int value() {{ {body} }} }}"));
            write(root, &format!("{module}/src/test/java/example/{class}Test.java"), format!("package example; import org.junit.jupiter.api.Test; import static org.junit.jupiter.api.Assertions.*; class {class}Test {{ @Test void works() {{ assertTrue({class}.value() > 0); }} }}"));
        }
        success(&[
            "init",
            "--workspace",
            root.to_str().unwrap(),
            "--executable",
            &executable,
        ]);
        let config: Value =
            serde_json::from_slice(&fs::read(root.join("impact.json")).unwrap()).unwrap();
        assert_eq!(
            config["modules"]["libs/core"],
            json!([]),
            "{tool}: {config}"
        );
        assert_eq!(
            config["modules"]["services/orders"],
            json!(["libs/core"]),
            "{config}"
        );
        git(root.to_str().unwrap(), &["init", "-q"]);
        commit(root, "nested modules");
        let executed = |root: &Path| -> Vec<String> {
            let actual = reports(root, tool);
            let mut executed: Vec<String> = actual["executed"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_owned())
                .collect();
            executed.sort();
            executed
        };
        // A change in the library selects it and the service that depends on it.
        let core = "libs/core/src/main/java/example/Core.java";
        let original = fs::read_to_string(root.join(core)).unwrap();
        write(root, core, original.replace("return 1;", "return 2;"));
        assert_eq!(
            select(root.to_str().unwrap(), "HEAD")["modules"],
            json!(["libs/core", "services/orders"]),
            "{tool}"
        );
        checked(run(root, &executable, false, &[]));
        assert_eq!(
            executed(root),
            [
                "libs/core:unit:example.CoreTest",
                "services/orders:unit:example.OrdersTest"
            ],
            "{tool}"
        );
        write(root, core, original);
        // A test-only change in the service builds the library without running its tests.
        let test = "services/orders/src/test/java/example/OrdersTest.java";
        let original = fs::read_to_string(root.join(test)).unwrap();
        write(root, test, format!("{original}\n// test only\n"));
        assert_eq!(
            select(root.to_str().unwrap(), "HEAD")["modules"],
            json!(["services/orders"]),
            "{tool}"
        );
        checked(run(root, &executable, false, &[]));
        assert_eq!(
            executed(root),
            ["services/orders:unit:example.OrdersTest"],
            "{tool}"
        );
    }
}

#[test]
#[ignore = "requires Java 17 and Maven/Gradle; run by fixture CI"]
fn native_java_consumer_of_kotlin_provider() {
    for (tool, executable) in tools() {
        let temp = fixture(tool);
        let root = temp.path().join("project");
        write(&root, "checkout/src/test/java/example/JavaKotlinTest.java", "package example; class JavaKotlinTest { @org.junit.jupiter.api.Test void formats() { org.junit.jupiter.api.Assertions.assertEquals(\"EUR:120\", new KotlinPriceFormatter().format(100)); } }");
        commit(&root, "Java consumer of Kotlin provider");
        checked(run(&root, &executable, true, &[]));
        assert_eq!(reports(&root, tool)["cases"], 18);
        success(&[
            "fixtures",
            "apply",
            "kotlin-source",
            "--workspace",
            root.to_str().unwrap(),
        ]);
        assert_eq!(
            select(root.to_str().unwrap(), "HEAD")["modules"],
            json!(["checkout", "pricing"])
        );
        assert!(!run(&root, &executable, false, &[]).status.success());
        let ignore = if tool == "maven" {
            "-Dmaven.test.failure.ignore=true"
        } else {
            "-PfixtureIgnoreFailures=true"
        };
        checked(run(&root, &executable, false, &[ignore]));
        let actual = reports(&root, tool);
        assert_eq!(actual["cases"], 13);
        assert_eq!(
            actual["failed"],
            json!([
                "checkout:unit:example.JavaKotlinTest",
                "pricing:unit:example.KotlinPriceFormatterTest"
            ])
        );
        assert_eq!(actual["errors"], json!([]));
    }
}

#[test]
#[ignore = "requires Java 17 and Maven; run by fixture CI"]
fn native_pom_edits_select_the_modules_whose_dependencies_changed() {
    if !tools().iter().any(|(tool, _)| *tool == "maven") {
        return;
    }
    let executable = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let temp = fixture("maven");
    let root = temp.path().join("project");
    let workspace = root.to_str().unwrap();
    let pom = fs::read_to_string(root.join("pom.xml")).unwrap();
    let output = temp.path().join("selection.json");
    let check = |command: &str, edited: &str| -> Value {
        write(&root, "pom.xml", edited);
        checked(cli(&[
            command,
            "--workspace",
            workspace,
            "--executable",
            &executable,
            "--base",
            "HEAD",
            "--output",
            output.to_str().unwrap(),
        ]));
        serde_json::from_slice(&fs::read(&output).unwrap()).unwrap()
    };
    // Only runtime uses Spring: the root's version property reaches its dependency alone.
    let spring = check(
        "run",
        &pom.replace(
            "<spring.version>6.1.16</spring.version>",
            "<spring.version>6.1.17</spring.version>",
        ),
    );
    assert_eq!(spring["mode"], "MODULES", "{spring:#}");
    assert_eq!(spring["modules"], json!(["runtime"]), "{spring:#}");
    assert_eq!(
        spring["dependencies_changed"],
        json!(["runtime"]),
        "{spring:#}"
    );
    let executed = reports(&root, "maven")["executed"].clone();
    assert_eq!(executed.as_array().unwrap().len(), 5, "{executed}");
    assert!(
        executed
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t.as_str().unwrap().starts_with("runtime:")),
        "{executed}"
    );
    // The Kotlin version is also the Kotlin plugin's: build configuration.
    let kotlin = check(
        "select",
        &pom.replace("<kotlin.version>2.2.21<", "<kotlin.version>2.2.20<"),
    );
    assert_eq!(kotlin["mode"], "ALL", "{kotlin:#}");
    assert!(
        kotlin["reason"]
            .as_str()
            .unwrap()
            .contains("beyond its dependencies"),
        "{kotlin:#}"
    );
    // A comment changes no effective model, and nothing builds.
    let comment = check(
        "run",
        &pom.replace("<modules>", "<!-- reviewed --><modules>"),
    );
    assert_eq!(comment["mode"], "NONE", "{comment:#}");
    assert_eq!(reports(&root, "maven")["executed"], json!([]));
    // A version property that reaches no dependency is read by something the models do not
    // show, so every module that inherits it runs.
    let unused = check(
        "select",
        &pom.replace(
            "<junit.version>",
            "<node.version>22.15.0</node.version><junit.version>",
        ),
    );
    assert_eq!(
        unused["dependencies_changed"],
        json!(["checkout", "pricing", "runtime"]),
        "{unused:#}"
    );
    // Plugins may read any other property: every module that inherits it runs.
    let property = check(
        "select",
        &pom.replace(
            "<junit.version>",
            "<surefire.timeout>60</surefire.timeout><junit.version>",
        ),
    );
    assert_eq!(property["mode"], "MODULES", "{property:#}");
    assert_eq!(
        property["dependencies_changed"],
        json!(["checkout", "pricing", "runtime"]),
        "{property:#}"
    );
}

#[test]
#[ignore = "requires Java 17 and Maven; run by fixture CI"]
fn native_maven_extension_skips_upstream_tests_without_pom_edits() {
    if !tools().iter().any(|(tool, _)| *tool == "maven") {
        return;
    }
    let executable = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    let temp = fixture("maven");
    let root = temp.path().join("project");
    let workspace = root.to_str().unwrap();
    // A project without the POM adapter: nothing wires a skip property to the test plugins.
    let pom = root.join("pom.xml");
    let adapted = fs::read_to_string(&pom).unwrap();
    let plain = adapted.replace(
        "<configuration><skipTests>${impact.skip}</skipTests></configuration>",
        "",
    );
    assert_ne!(plain, adapted);
    write(&root, "pom.xml", &plain);
    commit(&root, "no adapter");
    let poms = |root: &Path| {
        [
            "pom.xml",
            "pricing/pom.xml",
            "checkout/pom.xml",
            "runtime/pom.xml",
        ]
        .map(|p| fs::read_to_string(root.join(p)).unwrap())
    };
    let before = poms(&root);
    success(&[
        "refresh",
        "--workspace",
        workspace,
        "--executable",
        &executable,
    ]);
    assert_eq!(poms(&root), before, "refresh must not add a POM adapter");
    commit(&root, "refresh");
    // A checkout change builds pricing through -am; only checkout's tests may run.
    write(
        &root,
        "checkout/src/main/java/example/Note.java",
        "package example; class Note {}",
    );
    let output = temp.path().join("selection.json");
    checked(cli(&[
        "run",
        "--workspace",
        workspace,
        "--executable",
        &executable,
        "--base",
        "HEAD",
        "--output",
        output.to_str().unwrap(),
    ]));
    let selection: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
    assert_eq!(selection["modules"], json!(["checkout"]), "{selection}");
    let executed = reports(&root, "maven")["executed"].clone();
    let executed = executed.as_array().unwrap();
    assert!(!executed.is_empty());
    assert!(
        executed
            .iter()
            .all(|t| t.as_str().unwrap().starts_with("checkout:")),
        "{executed:?}"
    );
    assert!(
        root.join("pricing/target/classes").is_dir(),
        "-am builds pricing"
    );
}

#[test]
#[ignore = "requires Java 17 and Maven/Gradle; run by fixture CI"]
fn native_class_level_selection_runs_reaching_test_classes() {
    for (tool, executable) in tools() {
        let temp = fixture(&format!("single-{tool}"));
        let root = temp.path().join("project");
        let workspace = root.to_str().unwrap();
        let output = temp.path().join("selection.json");
        // `check` never compiles a source set that no Test task runs, such as a developer
        // tool reading local configuration; the class-level compile must skip it too.
        if tool == "gradle" {
            let build = fs::read_to_string(root.join("build.gradle")).unwrap();
            write(&root, "build.gradle", build + "sourceSets { tools }\n");
            write(
                &root,
                "src/tools/java/example/Tool.java",
                "package example; class Tool { String url = LocalConfig.URL; }",
            );
            success(&[
                "refresh",
                "--workspace",
                workspace,
                "--executable",
                &executable,
            ]);
            commit(&root, "Add an uncompilable tool source set");
        } else {
            write(
                &root,
                "src/site/xdoc/index.xml",
                "<document>example.StringUtils</document>",
            );
            write(
                &root,
                "src/site/ja/markdown/index.md",
                "`example.StringUtils`",
            );
            write(
                &root,
                "src/conf/pmd-exclude.properties",
                "example.StringUtils=UnusedPrivateMethod",
            );
            commit(&root, "Mention a production class in the Maven site");
        }
        let integration = if tool == "maven" {
            "integration"
        } else {
            "unit"
        };
        let unit = |names: &[&str]| -> Vec<String> {
            names
                .iter()
                .map(|n| {
                    let suite = if n.ends_with("IT") {
                        integration
                    } else {
                        "unit"
                    };
                    format!(".:{suite}:example.{n}")
                })
                .collect()
        };
        let cases: [(&str, &str, &str, &str, Vec<String>); 6] = [
            // Direct and transitive callers, across both Maven test plugins.
            (
                "src/main/java/example/Calculator.java",
                "a + b;",
                "b + a;",
                "SUBSET",
                unit(&["CalculatorIT", "CalculatorTest", "DiscountTest"]),
            ),
            (
                "src/main/java/example/StringUtils.java",
                "toUpperCase()",
                "toUpperCase(java.util.Locale.ROOT)",
                "SUBSET",
                unit(&["StringUtilsTest"]),
            ),
            // Reached only through Class.forName and its interface.
            (
                "src/main/java/example/EnglishGreeter.java",
                "\"Hello \"",
                "\"Hello\" + \" \"",
                "SUBSET",
                unit(&["GreeterTest"]),
            ),
            (
                "src/main/java/example/Unused.java",
                "42",
                "43",
                "NONE",
                vec![],
            ),
            // Inlined constants leave no reference; sources naming them are selected.
            (
                "src/main/java/example/Limits.java",
                "public static",
                "public static final int MIN = 0;\n    public static",
                "SUBSET",
                unit(&["LimitsTest"]),
            ),
            // A comment changes no class: the module compiles, and no test runs.
            (
                "src/main/java/example/Limits.java",
                "public static",
                "/* edited */ public static",
                "NONE",
                vec![],
            ),
        ];
        for (path, from, to, mode, executed) in cases {
            let file = root.join(path);
            let text = fs::read_to_string(&file).unwrap();
            assert!(text.contains(from), "{path}");
            fs::write(&file, text.replacen(from, to, 1)).unwrap();
            let args = [
                "run",
                "--workspace",
                workspace,
                "--executable",
                &executable,
                "--base",
                "HEAD",
                "--output",
                output.to_str().unwrap(),
            ];
            checked(cli(&args));
            let selection: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
            assert_eq!(selection["mode"], mode, "{tool} {path}: {selection}");
            assert_eq!(
                reports(&root, tool)["executed"],
                json!(executed),
                "{tool} {path}"
            );
            git(workspace, &["checkout", "--", path]);
        }
        if tool == "maven" {
            let pom = fs::read_to_string(root.join("pom.xml")).unwrap();
            for resource in [
                "<directory>src/site</directory>",
                "<directory>src/conf</directory><includes><include>**/*.properties</include></includes>",
            ] {
            let resources = format!("<testResources><testResource>{resource}</testResource></testResources>");
            write(
                &root,
                "pom.xml",
                pom.replacen("<build>", &format!("<build>{resources}"), 1),
            );
            success(&[
                "refresh",
                "--workspace",
                workspace,
                "--executable",
                &executable,
            ]);
            commit(&root, "Expose documentation as test resources");
            let file = root.join("src/main/java/example/StringUtils.java");
            let text = fs::read_to_string(&file).unwrap();
            fs::write(
                &file,
                text.replace("toUpperCase()", "toUpperCase(java.util.Locale.ROOT)"),
            )
            .unwrap();
            success(&[
                "run",
                "--workspace",
                workspace,
                "--executable",
                &executable,
                "--base",
                "HEAD",
                "--output",
                output.to_str().unwrap(),
            ]);
            let selection: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
            assert_eq!(selection["mode"], "MODULES", "{selection}");
            assert!(
                selection["reason"]
                    .as_str()
                    .unwrap()
                    .contains("names example.StringUtils"),
                "{selection}"
            );
            fs::write(file, text).unwrap();
            }
        }
        // A behavior change fails the selected tests, and the failure propagates.
        let file = root.join("src/main/java/example/Calculator.java");
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, text.replacen("a + b;", "a + b + 1;", 1)).unwrap();
        assert!(!run(&root, &executable, false, &[]).status.success());
        // A compile error fails in the compile step.
        fs::write(&file, "package example; class Calculator {").unwrap();
        assert!(!run(&root, &executable, false, &[]).status.success());
    }
}

#[test]
#[ignore = "requires Java 17 and Gradle; run by fixture CI"]
fn native_gradle_configuration_cache_module_and_class_level_runs() {
    for (tool, executable) in tools() {
        if tool != "gradle" {
            continue;
        }
        for class_level in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().join("project");
            let mut args = vec![
                "fixtures",
                "prepare",
                "--tool",
                "gradle",
                "--dest",
                root.to_str().unwrap(),
                "--git",
            ];
            if class_level {
                args.push("--class-level");
            }
            success(&args);
            success(&[
                "fixtures",
                "apply",
                "unrelated",
                "--workspace",
                root.to_str().unwrap(),
            ]);
            let output = temp.path().join("selection.json");
            let cached = |expected: &str| {
                let result = cli(&[
                    "run",
                    "--workspace",
                    root.to_str().unwrap(),
                    "--executable",
                    &executable,
                    "--base",
                    "HEAD",
                    "--output",
                    output.to_str().unwrap(),
                    "--",
                    "--configuration-cache",
                    "-PfixtureIgnoreFailures=true",
                ]);
                checked(result.clone());
                let log = String::from_utf8_lossy(&result.stdout);
                assert!(log.contains(expected), "{class_level}: {log}");
            };
            cached("Configuration cache entry stored");
            let selection: Value = serde_json::from_slice(&fs::read(&output).unwrap()).unwrap();
            let actual = reports(&root, tool);
            assert_eq!(
                actual["failed"],
                json!(["pricing:unit:example.CurrencyLabelTest"])
            );
            if class_level {
                assert_eq!(selection["mode"], "SUBSET", "{selection}");
                assert_eq!(
                    actual["executed"],
                    json!(["pricing:unit:example.CurrencyLabelTest"])
                );
            } else {
                assert_eq!(selection["mode"], "MODULES", "{selection}");
                // Identical arguments reuse the stored entry.
                cached("Reusing configuration cache");
            }
        }
    }
}
