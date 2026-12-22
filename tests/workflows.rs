#![cfg(unix)]
mod support;
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};
use support::*;

#[test]
fn every_fixture_has_one_selected_variant_and_full_verification_remains() {
    // CI-07: adding a manifest scenario without scheduling it must break this check.
    let workflow = fs::read_to_string(Path::new(ROOT).join(".github/workflows/ci.yml")).unwrap();
    let mut scheduled = BTreeMap::new();
    for line in workflow.lines() {
        if let Some((_, cases)) = line.split_once(") scenarios=(") {
            for case in cases.split(')').next().unwrap().split_whitespace() {
                *scheduled.entry(case.to_owned()).or_insert(0) += 1;
            }
        }
    }
    let manifest: Value =
        serde_json::from_slice(&fs::read(Path::new(ROOT).join("scenarios.json")).unwrap()).unwrap();
    let expected: BTreeMap<_, _> = manifest["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["id"].as_str().unwrap().to_owned(), 1))
        .collect();
    assert_eq!(scheduled, expected);
    // The full stage runs beside the selected stage, not after it.
    assert!(workflow.contains("full-tests:\n    name: All tests\n    needs: [rust, build]"));
    assert!(workflow.contains("--scenario all --selected --class-level"));
    assert!(!workflow.contains("pull_request_target"));
    // Full-suite mutation verification remains, on the scheduled fixture workflow.
    let fixtures =
        fs::read_to_string(Path::new(ROOT).join(".github/workflows/fixtures.yml")).unwrap();
    assert!(fixtures.contains("--scenario all\n"));
    assert!(fixtures.contains("--scenario all --selected"));
    assert!(fixtures.contains("samples/webshop/demo.sh"));
    let tests =
        fs::read_to_string(Path::new(ROOT).join(".github/workflows/java-tests.yml")).unwrap();
    assert!(tests.contains("fetch-depth: 0"));
    assert!(tests.contains("persist-credentials: false"));
    assert!(tests.contains("if: always()"));
    assert!(!tests.contains("continue-on-error"));
}

#[test]
fn event_modes_quote_inputs_and_propagate_build_failures() {
    // CI-01..06: execute the *same* shell script used by the real workflow.
    let temp = tempfile::tempdir().unwrap();
    let sieve = temp.path().join("sieve");
    executable(
        &sieve,
        r#"#!/bin/sh
printf '%s\000' "$@" >> "$CAPTURE"
command=$1
for arg do
 if [ "${next:-0}" = 1 ]; then output=$arg; next=0; fi
 if [ "$arg" = --output ]; then next=1; fi
done
printf '{"mode":"%s"}\n' "$DECISION" > "$output"
if [ "$command" = run ]; then exit "$BUILD_EXIT"; fi
"#,
    );
    for (event, pr, push, mode, decision, exit, expected_base, expected_calls) in [
        (
            "pull_request",
            "pr-base",
            "push-base",
            "selected",
            "MODULES",
            0,
            Some("pr-base"),
            2,
        ),
        (
            "pull_request",
            "$(touch injected); spaced",
            "",
            "selected",
            "MODULES",
            0,
            Some("$(touch injected); spaced"),
            2,
        ),
        (
            "push",
            "",
            "previous",
            "selected",
            "MODULES",
            0,
            Some("previous"),
            2,
        ),
        ("push", "", "", "selected", "ALL", 0, None, 1),
        (
            "push",
            "",
            "0000000000000000000000000000000000000000",
            "selected",
            "ALL",
            0,
            None,
            1,
        ),
        ("workflow_dispatch", "", "", "selected", "ALL", 0, None, 1),
        ("pull_request", "", "", "selected", "ALL", 0, None, 1),
        ("pull_request", "pr-base", "", "full", "ALL", 0, None, 1),
        (
            "pull_request",
            "pr-base",
            "",
            "selected",
            "NONE",
            0,
            Some("pr-base"),
            2,
        ),
        (
            "pull_request",
            "pr-base",
            "",
            "selected",
            "MODULES",
            7,
            Some("pr-base"),
            2,
        ),
    ] {
        let capture = temp.path().join("argv");
        fs::write(&capture, "").unwrap();
        let result = Command::new("bash")
            .arg(Path::new(ROOT).join("scripts/ci-test-stage.sh"))
            .current_dir(temp.path())
            .env("BUILD_TOOL", "maven")
            .env("MODE", mode)
            .env("EVENT_NAME", event)
            .env("PR_BASE", pr)
            .env("PUSH_BASE", push)
            .env("SIEVE_BIN", &sieve)
            .env("SELECTION_DIR", temp.path().join("reports"))
            .env("CAPTURE", &capture)
            .env("DECISION", decision)
            .env("BUILD_EXIT", exit.to_string())
            .output()
            .unwrap();
        assert_eq!(
            result.status.code(),
            Some(exit),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = fs::read(&capture).unwrap();
        let args: Vec<_> = bytes
            .split(|b| *b == 0)
            .filter(|v| !v.is_empty())
            .map(|v| std::str::from_utf8(v).unwrap())
            .collect();
        assert_eq!(
            args.iter()
                .filter(|a| **a == "select" || **a == "run")
                .count(),
            expected_calls
        );
        if let Some(base) = expected_base {
            assert!(args.windows(2).any(|a| a == ["--base", base]));
        } else {
            assert!(args.contains(&"--full"));
            assert!(!args.contains(&"--base"));
        }
        assert!(!temp.path().join("injected").exists());
        assert!(temp.path().join("reports/maven-selection.json").exists());
    }
    let invalid = Command::new("bash")
        .arg(Path::new(ROOT).join("scripts/ci-test-stage.sh"))
        .current_dir(temp.path())
        .env("BUILD_TOOL", "maven")
        .env("MODE", "invalid")
        .output()
        .unwrap();
    assert_eq!(invalid.status.code(), Some(2));
}

#[test]
fn documentation_changes_skip_only_jobs_that_cannot_read_them() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_str().unwrap();
    git(root, &["init", "-q"]);
    write(temp.path(), "base.txt", "base");
    let base = commit(temp.path(), "base");
    let classify = |event: &str, base: &str| {
        let output = Command::new("bash")
            .arg(Path::new(ROOT).join("scripts/ci-changes.sh"))
            .current_dir(temp.path())
            .env("EVENT_NAME", event)
            .env("PR_BASE", base)
            .env("PUSH_BASE", base)
            .output()
            .unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    for (path, code) in [
        ("README.md", "code=false"),
        ("docs/performance-results.json", "code=false"),
        ("site/index.html", "code=false"),
        ("docs/adr/0007-x.md", "code=false"),
        // Fixture and sample READMEs are scenario inputs.
        ("projects/maven/README.md", "code=true"),
        ("samples/bookstore/README.md", "code=true"),
        ("src/main.rs", "code=true"),
        (".github/workflows/ci.yml", "code=true"),
    ] {
        git(root, &["reset", "-q", "--hard", base.trim()]);
        write(temp.path(), path, "changed");
        commit(temp.path(), path);
        assert_eq!(classify("push", base.trim()), code, "{path}");
        assert_eq!(classify("pull_request", base.trim()), code, "{path}");
    }
    // Without a usable base, everything runs.
    for (event, base) in [
        ("push", "0000000000000000000000000000000000000000"),
        ("push", ""),
        ("push", "unknown-revision"),
        ("workflow_dispatch", base.trim()),
        ("schedule", base.trim()),
    ] {
        assert_eq!(classify(event, base), "code=true", "{event} {base}");
    }
}

#[test]
fn record_shards_name_existing_tests() {
    let script = fs::read_to_string(Path::new(ROOT).join("scripts/ci-records-shard.sh")).unwrap();
    let tests = fs::read_to_string(Path::new(ROOT).join("tests/records.rs")).unwrap();
    let named: Vec<&str> = script
        .lines()
        .map(str::trim)
        .filter(|line| line.chars().all(|c| c.is_ascii_lowercase() || c == '_') && line.len() > 20)
        .collect();
    assert!(named.len() >= 6, "{named:?}");
    for name in named {
        assert!(tests.contains(&format!("fn {name}()")), "{name}");
    }
    // The remainder shard is what makes the split complete.
    assert!(script.contains("args+=(--skip \"$name\")"));
    let workflow = fs::read_to_string(Path::new(ROOT).join(".github/workflows/ci.yml")).unwrap();
    assert!(workflow.contains("shard: [walks, selection, projects, rest]"));
}

#[test]
fn ci_cost_counts_parallel_and_failed_jobs() {
    let temp = tempfile::tempdir().unwrap();
    write(
        temp.path(),
        "jobs.json",
        r#"{"jobs":[
      {"name":"a","status":"completed","conclusion":"success","started_at":"2026-01-01T00:00:00Z","completed_at":"2026-01-01T00:00:20Z"},
      {"name":"b","status":"completed","conclusion":"failure","started_at":"2026-01-01T00:00:10Z","completed_at":"2026-01-01T00:00:30Z"},
      {"name":"skipped","status":"completed","conclusion":"skipped","started_at":null,"completed_at":null}
    ]}"#,
    );
    let result = Command::new("bash")
        .arg(Path::new(ROOT).join("scripts/ci-cost.sh"))
        .arg("--input")
        .arg(temp.path().join("jobs.json"))
        .output()
        .unwrap();
    assert!(result.status.success());
    let report: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["aggregate_runner_seconds"], 40);
    assert_eq!(report["observed_wall_seconds"], 30);
    assert_eq!(report["completed_jobs"], 3);
    assert_eq!(report["timed_jobs"], 2);
}
