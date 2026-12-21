#![cfg(unix)]
mod support;
use serde_json::{json, Value};
use std::fs;
use support::*;

#[test]
fn replay_compares_poms_once_and_checks_the_graph_with_the_requested_profile() {
    let temp = fixture("maven");
    let root = temp.path().join("project");
    let pom = "runtime/pom.xml";
    let xml = fs::read_to_string(root.join(pom)).unwrap();
    write(&root, pom, xml.replace("${spring.version}", "6.1.17"));
    commit(&root, "bump Spring");
    let build = temp.path().join("build");
    executable(
        &build,
        r#"#!/bin/sh
set -eu
case "$*" in *-Pci*) ;; *) exit 2 ;; esac
for arg do
  case "$arg" in -Doutput=*)
    echo model >> "$0.calls"
    {
      echo '<projects>'
      cat pom.xml
      for module in pricing checkout runtime; do
        sed 's@</parent>@</parent><groupId>example</groupId>@' "$module/pom.xml"
      done
      echo '</projects>'
    } > "${arg#*=}"
    exit 0 ;;
  esac
done
echo verify >> "$0.calls"
mkdir -p runtime/target/surefire-reports
echo '<testsuite><testcase classname="SpringTest" name="starts"/></testsuite>' > runtime/target/surefire-reports/TEST-SpringTest.xml
"#,
    );
    let replay = |flags: &[&str]| {
        let mut args = vec![
            "replay",
            "--workspace",
            root.to_str().unwrap(),
            "--commits",
            "1",
            "--executable",
            build.to_str().unwrap(),
        ];
        args.extend_from_slice(flags);
        args.extend(["--", "-Pci"]);
        let report = success(&args);
        report["records"][0]["selection"].clone()
    };
    let preview = replay(&[]);
    assert_eq!(preview["changed"], json!([pom]), "{preview}");
    assert_eq!(preview["modules"], json!(["runtime"]), "{preview}");
    let selected = replay(&["--run"]);
    assert_eq!(selected["mode"], "MODULES", "{selected}");
    assert_eq!(selected["modules"], preview["modules"]);
    let calls = fs::read_to_string(temp.path().join("build.calls")).unwrap();
    assert_eq!(calls, "model\nmodel\nverify\nmodel\nmodel\nverify\n");

    write(&root, pom, xml.replace("<dependencies>", "<dependencies><dependency><groupId>example</groupId><artifactId>pricing</artifactId></dependency>"));
    commit(&root, "new edge missing from impact.json");
    let changed = replay(&[]);
    assert_eq!(changed["mode"], "ALL", "{changed}");
    assert!(
        changed["reason"]
            .as_str()
            .unwrap()
            .contains("runtime now depends on pricing"),
        "{changed}"
    );
}

#[test]
fn replay_requires_a_nonempty_passing_reference_for_planted_credit() {
    let temp = fixture("maven");
    let root = temp.path().join("project");
    write(
        &root,
        "pricing/src/main/java/example/Unused.java",
        "package example; class Unused { boolean value() { return true; } }\n",
    );
    commit(&root, "unused method");
    let build = temp.path().join("build");
    let replay = || {
        cli(&[
            "replay",
            "--workspace",
            root.to_str().unwrap(),
            "--commits",
            "1",
            "--run",
            "--plant",
            "--executable",
            build.to_str().unwrap(),
        ])
    };
    executable(&build, "#!/bin/sh\nexit 0\n");
    let empty = replay();
    assert_eq!(empty.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&empty.stderr).contains("No usable timing pairs"));
    assert!(String::from_utf8_lossy(&empty.stderr)
        .contains("Full references without usable test cases: 1"));
    let report: Value = serde_json::from_slice(&empty.stdout).unwrap();
    assert_eq!(report["summary"]["inconclusive_runs"], 1);
    assert_eq!(
        report["records"][0]["selected"]["report_error"],
        Value::Null
    );

    // Failure-ignore builds still write failing XML while returning 0.
    let build_with_case = |result: &str| {
        executable(
            &build,
            &format!(
                r#"#!/bin/sh
mkdir -p pricing/target/surefire-reports
echo '<testsuite><testcase classname="PriceTest" name="tax">{result}</testcase></testsuite>' > pricing/target/surefire-reports/TEST-PriceTest.xml
"#
            ),
        );
    };
    build_with_case("<failure/>");
    let red = replay();
    assert!(red.status.success());
    let report: Value = serde_json::from_slice(&red.stdout).unwrap();
    assert_eq!(
        report["records"][0]["full"]["failed"],
        json!(["pricing:unit:PriceTest"])
    );
    assert_eq!(report["summary"]["planted"]["exercised"], 0);
    assert_eq!(report["summary"]["planted"]["detected"], 0);

    for tag in ["flakyError", "flakyFailure"] {
        build_with_case(&format!("<{tag}/>"));
        let retried = replay();
        assert_eq!(retried.status.code(), Some(1));
        let report: Value = serde_json::from_slice(&retried.stdout).unwrap();
        assert_eq!(
            report["records"][0]["full"]["report_error"],
            "passed only on retry: pricing:unit:PriceTest#tax"
        );
        assert!(String::from_utf8_lossy(&retried.stderr).contains("No usable timing pairs"));
    }

    // Both runs fail the same class. Neither a sibling failure nor an error in
    // place of an assertion failure reproduces the full reference.
    executable(
        &build,
        r#"#!/bin/sh
result='<testcase classname="PriceTest" name="tax"><failure/></testcase>'
for arg do
  if [ "$arg" = -pl ]; then
    result='<testcase classname="PriceTest" name="tax"><error/></testcase><testcase classname="PriceTest" name="price"><failure/></testcase>'
  fi
done
mkdir -p pricing/target/surefire-reports
echo "<testsuite>$result</testsuite>" > pricing/target/surefire-reports/TEST-PriceTest.xml
exit 1
"#,
    );
    let different = replay();
    assert_eq!(different.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&different.stdout).unwrap();
    assert_eq!(
        report["records"][0]["missed"],
        json!(["pricing:unit:PriceTest#tax (failure)"])
    );
    assert!(String::from_utf8_lossy(&different.stderr).contains("No usable timing pairs"));

    // Only the reference needs executed cases. A docs-only selection builds nothing.
    write(&root, "README.md", "Documentation only.\n");
    commit(&root, "docs");
    build_with_case("");
    let docs = replay();
    assert!(docs.status.success());
    let report: Value = serde_json::from_slice(&docs.stdout).unwrap();
    let record = &report["records"][0];
    assert_eq!(record["selection"]["mode"], "NONE");
    assert_eq!(record["full"]["cases"], 1);
    assert_eq!(record["selected"]["cases"], 0);
    assert_eq!(record["inconclusive"], false);
}

#[test]
fn replay_rejects_unusable_reference_and_unreproduced_test_failures() {
    for inconclusive in [true, false] {
        let temp = fixture("maven");
        let root = temp.path().join("project");
        if inconclusive {
            write(&root, "README.md", "Documentation only.\n");
        } else {
            write(
                &root,
                "pricing/src/main/java/example/NewPrice.java",
                "package example; class NewPrice {}\n",
            );
        }
        commit(&root, "edit");
        let build = temp.path().join("build-tool");
        executable(
            &build,
            if inconclusive {
                "#!/bin/sh\nfor arg do\n  if [ \"$arg\" = verify ]; then exit 1; fi\ndone\nexit 0\n"
            } else {
                r#"#!/bin/sh
selected=0
for arg do
  if [ "$arg" = -pl ]; then selected=1; fi
done
mkdir -p pricing/target/surefire-reports
if [ "$selected" = 1 ]; then
  echo '<testsuite><testcase classname="example.PriceTest" name="price"/></testsuite>' > pricing/target/surefire-reports/TEST-example.PriceTest.xml
  exit 0
fi
echo '<testsuite><testcase classname="example.PriceTest" name="price"><failure/></testcase></testsuite>' > pricing/target/surefire-reports/TEST-example.PriceTest.xml
exit 1
"#
            },
        );
        let report = temp.path().join("replay.json");
        let output = cli(&[
            "replay",
            "--workspace",
            root.to_str().unwrap(),
            "--commits",
            "1",
            "--run",
            "--executable",
            build.to_str().unwrap(),
            "--output",
            report.to_str().unwrap(),
        ]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        let markdown = fs::read_to_string(format!("{}.md", report.display())).unwrap();
        assert!(String::from_utf8_lossy(&output.stderr).contains(&markdown));
        assert!(markdown.contains("No usable timing pairs; no savings can be reported."));
        assert!(markdown.contains("Excluded from savings: 1 replayed commits"));
        let report: Value = serde_json::from_slice(&fs::read(report).unwrap()).unwrap();
        let record = &report["records"][0];
        assert_eq!(record["full"]["exit"], 1);
        assert_eq!(record["selected"]["exit"], 0);
        assert_eq!(record["inconclusive"], inconclusive);
        assert!(report["summary"]["missed_failures"].as_u64().unwrap() > 0);
        if inconclusive {
            assert_eq!(record["selection"]["mode"], "NONE");
            assert_eq!(report["summary"]["inconclusive_runs"], 1);
        } else {
            assert_eq!(
                record["selected"]["executed"],
                serde_json::json!(["pricing:unit:example.PriceTest"])
            );
            assert!(record["missed"]
                .as_array()
                .unwrap()
                .iter()
                .any(|id| id == "pricing:unit:example.PriceTest"));
        }
    }
}

#[test]
#[ignore = "requires Java 17 and Maven; run by fixture CI"]
fn static_replay_plants_bugs_and_a_broken_selector_misses_them() {
    let temp = fixture("maven");
    let root = temp.path().join("project");
    let calculator = "pricing/src/main/java/example/PriceCalculator.java";
    let text = fs::read_to_string(root.join(calculator)).unwrap();
    // Behavior stays the same, so the commit's own full run passes.
    let from = "return net + net * new TaxRules().percent() / 100;";
    assert!(text.contains(from));
    write(
        &root,
        calculator,
        text.replace(from, "return net + (net * new TaxRules().percent()) / 100;"),
    );
    commit(&root, "pricing: group the tax term");
    let maven = std::env::var("IMPACT_MAVEN").unwrap_or_else(|_| "mvn".into());
    for broken in [false, true] {
        let report = temp.path().join(format!("replay-{broken}.json"));
        let mut command = std::process::Command::new(BIN);
        command.args([
            "replay",
            "--workspace",
            root.to_str().unwrap(),
            "--commits",
            "1",
            "--run",
            "--plant",
            "--executable",
            &maven,
            "--output",
            report.to_str().unwrap(),
            "--",
            "-q",
            "-Dmaven.test.failure.ignore=true",
        ]);
        if broken {
            command.env("SIEVE_BROKEN_SELECTOR", "1");
        }
        let output = command.output().unwrap();
        let report: Value = serde_json::from_slice(&fs::read(&report).unwrap()).unwrap();
        let planted = &report["records"][0]["planted"];
        assert!(planted["mutant"].is_string(), "{planted:#}");
        assert_eq!(planted["detected"], true, "{planted:#}");
        assert_eq!(report["summary"]["planted"]["exercised"], 1);
        if broken {
            assert_eq!(output.status.code(), Some(1));
            assert!(
                !planted["missed"].as_array().unwrap().is_empty(),
                "{planted:#}"
            );
            assert_eq!(report["summary"]["planted"]["missed"], 1);
        } else {
            assert_eq!(
                output.status.code(),
                Some(0),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(planted["missed"], serde_json::json!([]), "{planted:#}");
            assert_eq!(report["summary"]["planted"]["missed"], 0);
        }
    }
}

#[test]
fn replay_preview_keeps_json_stdout_and_explains_absent_measurements() {
    let temp = fixture("maven");
    let root = temp.path().join("project");
    write(&root, "README.md", "Documentation only.\n");
    commit(&root, "edit");
    let output = cli(&[
        "replay",
        "--workspace",
        root.to_str().unwrap(),
        "--commits",
        "1",
    ]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["summary"]["replayed"], 1);
    assert_eq!(report["summary"]["modes"]["NONE"], 1);
    assert!(report["summary"].get("full_seconds").is_none());
    assert!(String::from_utf8_lossy(&output.stderr).contains("Preview only: no builds ran"));
}
