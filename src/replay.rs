//! Replays recent history: selects tests for each commit against its parent and, with
//! `--run`, compares the selected run with the full suite on the same revision.
use crate::{timing, timing::Timed, Config, Result};
use serde_json::{json, Value};
use std::{collections::BTreeMap, env, fs, path::Path, process::Command};

const USAGE: &str = "sieve replay --workspace PATH [--commits N] [--run | --walk] [--plant]\n\
    [--executable PATH] [--output FILE] [-- BUILD_ARGS]\n\n\
    Uses the workspace's impact.json for each of the last N first-parent commits.\n\
    --run executes the full suite and the selection on every commit from clean trees and\n\
    reports missed failures and inconclusive builds (exit 1); --plant also plants a bug in\n\
    changed main code when the full suite passed, so a selection that misses it fails.\n\
    --walk (local mode, single-module Maven or Gradle) applies the commits in order to one working\n\
    tree, carrying test records and build output forward, and compares `sieve run` with a\n\
    native full build; --plant requires a passing full reference here too.\n\
    JSON goes to stdout or --output FILE. A readable report goes to stderr and, with\n\
    --output, is also saved as FILE.md; build logs are kept in FILE.logs.";

pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=Sieve Replay",
            "-c",
            "user.email=replay@example.invalid",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Commits the checked-out tree plus the Sieve configuration, as a maintained setup would.
fn configure(clone: &Path, workspace: &Path, config: &mut Config, parent: bool) -> Result<String> {
    if config.tool == "maven" {
        for module in config.modules.keys() {
            let pom = workspace.join(module).join("pom.xml");
            let xml = fs::read_to_string(&pom).map_err(|e| format!("{}: {e}", pom.display()))?;
            fs::write(&pom, crate::setup::maintained_pom(workspace, module, &xml)?)?;
        }
    }
    // Both snapshots need the parent's fingerprint: a synthetic impact.json diff forces ALL.
    if parent && !crate::js::is_js(&config.tool) {
        config.build_fingerprint = Some(crate::fingerprint::build_inputs_with_logic(
            workspace,
            &config.build_logic,
        )?);
    }
    fs::write(
        workspace.join("impact.json"),
        serde_json::to_string_pretty(&config)? + "\n",
    )?;
    git(clone, &["add", "-A"])?;
    git(
        clone,
        &[
            "commit",
            "-q",
            "--no-verify",
            "--allow-empty",
            "-m",
            if parent {
                "configured parent"
            } else {
                "configured commit"
            },
        ],
    )?;
    git(clone, &["rev-parse", "HEAD"])
}

/// Runs `sieve run` with a clean tree and returns its timing and native test reports.
fn execute(
    clone: &Path,
    workspace: &Path,
    config: &Config,
    selection: &[&str],
    extra: &[String],
    log: &Path,
) -> Result<Timed> {
    // Installed JavaScript dependencies survive, like a warm CI cache.
    git(clone, &["clean", "-fdxq", "-e", "node_modules"])?;
    let mut command = Command::new(env::current_exe()?);
    // The test hook breaks the selector, never the full reference it is judged against.
    let full = selection.contains(&"--full");
    if full {
        command.env_remove("SIEVE_BROKEN_SELECTOR");
    }
    timing::run(
        command
            .env("SIEVE_JS_RESULTS", "1")
            .arg("run")
            .arg("--workspace")
            .arg(workspace)
            .args(selection)
            .arg("--")
            .args(extra),
        log,
        workspace,
        &config.tool,
        full,
    )
}

fn skip_plant(plant: bool, reference: &Timed) -> Option<Value> {
    (plant && (reference.inconclusive() || !reference.failed.is_empty())).then(|| {
        json!({"mutant": null, "inconclusive": true, "reason": "unmutated reference failed or was inconclusive"})
    })
}

fn read_selection(path: &Path, selected: &mut Timed) -> Value {
    let read = || -> Result<Value> { Ok(serde_json::from_slice(&fs::read(path)?)?) };
    match read() {
        Ok(selection) => selection,
        Err(error) => {
            selected
                .report_error
                .get_or_insert_with(|| format!("cannot read selection JSON: {error}"));
            Value::Null
        }
    }
}

/// Separate production-source edits from cheap no-build decisions and early failures.
fn source_feedback(pairs: &[(&Value, f64, f64)], reference: &str) -> String {
    let mut full = Vec::new();
    let mut selected = Vec::new();
    let mut slower = 0;
    let mut long = 0;
    let mut target = 0;
    for &(record, before, after) in pairs {
        let selection = &record["selection"];
        let source = selection["changed"].as_array().is_some_and(|paths| {
            paths.iter().filter_map(Value::as_str).any(|path| {
                (path.starts_with("src/main/") || path.contains("/src/main/"))
                    && (path.ends_with(".java") || path.ends_with(".kt"))
            })
        });
        let green = |run: &Value| {
            run["exit"] == 0
                && run["failed"].as_array().is_some_and(Vec::is_empty)
                && run["cases"].as_u64().is_some_and(|n| n > 0)
        };
        if !source
            || selection["mode"] == "NONE"
            || !green(&record[reference])
            || !green(&record["selected"])
        {
            continue;
        }
        full.push(before);
        selected.push(after);
        slower += usize::from(after > before);
        if before >= 1200.0 {
            long += 1;
            target += usize::from(after <= 300.0);
        }
    }
    if full.is_empty() {
        return String::new();
    }
    let median = |times: &[f64]| timing::stats(times)["median"].as_f64().unwrap();
    let mut text = format!("\nPassing Java/Kotlin `src/main` edits with executed tests: {} pairs. Median feedback time: full {:.1} s → selected {:.1} s; slower selected runs: {slower}.\n", full.len(), median(&full), median(&selected));
    if long > 0 {
        text += &format!("\nFull ≥20 min and selected ≤5 min: {target} of {long} eligible pairs. Repeat each edit before claiming a speedup.\n");
    }
    text
}

/// A reviewable view of the existing JSON; only usable pairs contribute to savings.
fn markdown(report: &Value) -> String {
    let records = report["records"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let replayed: Vec<_> = records
        .iter()
        .filter(|r| r.get("skipped").is_none())
        .collect();
    let walk = report["mode"] == "walk";
    let measured = walk || report["summary"].get("full_seconds").is_some();
    let reference = if walk { "native" } else { "full" };
    let compared = replayed
        .iter()
        .filter(|r| r[reference].is_object() && r["selected"].is_object())
        .count();
    let inconclusive = replayed
        .iter()
        .filter(|r| r["inconclusive"] == true)
        .count();
    let added_failures = |r: &Value| {
        ["failed", "failed_cases"].iter().any(|&key| {
            r["selected"][key].as_array().is_some_and(|selected| {
                selected.iter().any(|failure| {
                    r[reference][key]
                        .as_array()
                        .is_none_or(|full| !full.contains(failure))
                })
            })
        })
    };
    // A run that fetched dependencies or images the other reused started colder: its
    // pair says more about the caches than about the selection.
    let fetched = |run: &Value| {
        let cold = &run["cold_start"];
        ["artifacts", "images"]
            .iter()
            .any(|key| cold[key].as_u64().unwrap_or(0) > 0)
            || cold["image_pull_seconds"].as_f64().unwrap_or(0.0) > 0.0
    };
    let cold: Vec<_> = replayed
        .iter()
        .filter(|r| fetched(&r[reference]) || fetched(&r["selected"]))
        .collect();
    let pairs: Vec<_> = replayed
        .iter()
        .filter_map(|r| {
            if r["inconclusive"] != false
                || !r["missed"].as_array()?.is_empty()
                || added_failures(r)
                || r[reference]["exit"] != r["selected"]["exit"]
                || fetched(&r[reference])
                || fetched(&r["selected"])
            {
                return None;
            }
            let full = r[reference]["seconds"].as_f64()?;
            let selected = r["selected"]["seconds"].as_f64()?;
            (full.is_finite() && selected.is_finite() && full >= 0.0 && selected >= 0.0)
                .then_some((*r, full, selected))
        })
        .collect();
    let mut text = format!(
        "# Sieve replay report\n\nRecorded commits: {}; replayed: {}; skipped: {}.\n\n",
        records.len(),
        replayed.len(),
        records.len() - replayed.len()
    );
    if measured {
        text += &format!("Compared commits: {compared}; inconclusive: {inconclusive}; usable timing pairs: {}.\n\n", pairs.len());
        text += "| Selection mode | Commits | Timed pairs | Full (s) | Selected (s) | Saved (s) |\n| --- | ---: | ---: | ---: | ---: | ---: |\n";
    } else {
        text += "Preview only: no builds ran, so there is no measured time or failure evidence.\n\n| Selection mode | Commits |\n| --- | ---: |\n";
    }
    for mode in ["ALL", "MODULES", "SUBSET", "NONE"] {
        let count = replayed
            .iter()
            .filter(|r| r["selection"]["mode"] == mode)
            .count();
        if measured {
            let chosen: Vec<_> = pairs
                .iter()
                .filter(|(r, _, _)| r["selection"]["mode"] == mode)
                .collect();
            let full: f64 = chosen.iter().map(|(_, full, _)| full).sum();
            let selected: f64 = chosen.iter().map(|(_, _, selected)| selected).sum();
            text += &if chosen.is_empty() {
                format!("| {mode} | {count} | 0 | — | — | — |\n")
            } else {
                format!(
                    "| {mode} | {count} | {} | {full:.1} | {selected:.1} | {:.1} |\n",
                    chosen.len(),
                    full - selected
                )
            };
        } else {
            text += &format!("| {mode} | {count} |\n");
        }
    }
    let mut reasons = BTreeMap::new();
    for record in replayed.iter().filter(|r| r["selection"]["mode"] == "ALL") {
        let reason = record["selection"]["reason"]
            .as_str()
            .filter(|reason| !reason.trim().is_empty())
            .unwrap_or("Reason unavailable");
        *reasons.entry(reason).or_insert(0usize) += 1;
    }
    if !reasons.is_empty() {
        text += "\nFull-suite selection reasons:\n\n| Reason | Commits |\n| --- | ---: |\n";
        for (reason, count) in reasons {
            let mut escaped = String::new();
            for ch in reason.chars() {
                if "\\`*_[]<>|&".contains(ch) {
                    escaped.push('\\');
                }
                escaped.push(if ch.is_control() { ' ' } else { ch });
            }
            text += &format!("| {escaped} | {count} |\n");
        }
    }
    if measured {
        let full: f64 = pairs.iter().map(|(_, full, _)| full).sum();
        let selected: f64 = pairs.iter().map(|(_, _, selected)| selected).sum();
        if pairs.is_empty() {
            text += "\nNo usable timing pairs; no savings can be reported.\n";
        } else {
            text += &format!("\nMeasured paired build wall time: full {full:.1} s → selected {selected:.1} s; saved {:.1} s", full - selected);
            if full > 0.0 {
                text += &format!(" ({:.1}%)", 100.0 * (full - selected) / full);
            }
            text += ". Negative savings mean a slower selected run.\n";
        }
        text += &source_feedback(&pairs, reference);
        text += &format!("\nExcluded from savings: {} replayed commits with differing failures or exits, validation problems, unequal caches, or missing/invalid timing. These are build wall times, not total CI job time.\n", replayed.len() - pairs.len());
        let empty = replayed
            .iter()
            .filter(|r| r[reference]["cases"] == 0 && r[reference]["report_error"].is_string())
            .count();
        if empty > 0 {
            text += &format!("Full references without usable test cases: {empty}. Check test discovery and report paths.\n");
        }
        if !cold.is_empty() {
            let total = |key: &str| -> u64 {
                cold.iter()
                    .flat_map(|r| {
                        [
                            &r[reference]["cold_start"][key],
                            &r["selected"]["cold_start"][key],
                        ]
                    })
                    .filter_map(Value::as_u64)
                    .sum()
            };
            text += &format!("Unequal caches: in {} pairs a run fetched what the other reused ({} artifacts, {:.1} MB, {} container images in all); rerun with warm caches to compare them.\n", cold.len(), total("artifacts"), total("artifact_bytes") as f64 / 1_000_000.0, total("images"));
        }
        if walk {
            text += "The full reference is the native build; warm-up and planted-bug runs are excluded from timing.\n";
        } else {
            text += "The full reference is `sieve run --full`; both runs start from clean trees.\n";
        }
        let failing: Vec<_> = replayed
            .iter()
            .filter(|r| {
                r[reference]["failed"]
                    .as_array()
                    .is_some_and(|f| !f.is_empty())
            })
            .collect();
        let reproduced = failing
            .iter()
            .filter(|r| {
                r["inconclusive"] == false && r["missed"].as_array().is_some_and(Vec::is_empty)
            })
            .count();
        text += &format!("\nObserved full runs with test failures: {}; all reported failures reproduced by selection: {reproduced}.\n", failing.len());
        if failing.is_empty() {
            text += "No observed full-suite test failures in this history window; it provides no real-failure detection evidence.\n";
        } else if reproduced < failing.len() {
            text += &format!("{} failing full runs were not fully reproduced or could not be assessed; inspect the JSON and logs.\n", failing.len() - reproduced);
        }
        let selected_only = replayed.iter().filter(|r| added_failures(r)).count();
        text +=
            &format!("Selected runs with failures absent from the full run: {selected_only}.\n");
        let planted: Vec<_> = replayed.iter().filter_map(|r| r.get("planted")).collect();
        if !planted.is_empty() {
            let exercised = planted.iter().filter(|p| p["mutant"].is_string()).count();
            let failing = planted.iter().filter(|p| p["detected"] == true).count();
            let caught = planted
                .iter()
                .filter(|p| {
                    p["detected"] == true
                        && p["inconclusive"] == false
                        && p["missed"].as_array().is_some_and(Vec::is_empty)
                })
                .count();
            let inconclusive = planted.iter().filter(|p| p["inconclusive"] == true).count();
            text += &format!("\nPlanted bugs: {exercised} exercised; {failing} caused full-suite test failures; {caught} fully reproduced by selection; {inconclusive} inconclusive.\n");
        }
        text += &format!("\nMissed failures or validation problems: {} (see JSON for each test or build/report error).\n", report["summary"]["missed_failures"].as_u64().unwrap_or(0));
    }
    text += "\nThese observations do not establish safety for future changes. Review skipped and inconclusive commits and retain full-suite validation during rollout.\n";
    text
}

fn write_report(report: &Value, output: Option<&str>) -> Result<()> {
    let json = serde_json::to_string_pretty(report)? + "\n";
    let summary = markdown(report);
    match output {
        Some(path) => {
            fs::write(path, &json)?;
            // A sidecar failure must not replace the replay's validation result.
            if let Err(error) = fs::write(format!("{path}.md"), &summary) {
                eprintln!("Cannot write replay Markdown report: {error}");
            }
        }
        None => print!("{json}"),
    }
    eprintln!("{summary}");
    Ok(())
}

pub fn main(args: Vec<String>) -> Result<u8> {
    let mut workspace = None;
    let mut commits = 20usize;
    let mut run = false;
    let mut walk_history = false;
    let mut plant = false;
    let mut executable = None;
    let mut output = None;
    let mut extra = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                extra.extend(args.by_ref());
                break;
            }
            "--run" => run = true,
            "--walk" => walk_history = true,
            "--plant" => plant = true,
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(0);
            }
            "--workspace" | "--commits" | "--executable" | "--output" => {
                let value = args
                    .next()
                    .ok_or_else(|| format!("Missing value for {arg}"))?;
                match arg.as_str() {
                    "--workspace" => workspace = Some(value),
                    "--commits" => commits = value.parse()?,
                    "--executable" => executable = Some(value),
                    _ => output = Some(value),
                }
            }
            _ => return Err(format!("Unknown option: {arg}").into()),
        }
    }
    let workspace = Path::new(&workspace.ok_or("--workspace is required")?).canonicalize()?;
    let mut config = Config::read(&workspace)?;
    if walk_history && crate::js::is_js(&config.tool) {
        return Err("--walk needs local mode, which supports only Maven and Gradle".into());
    }
    if walk_history {
        return walk(
            &workspace, &config, commits, plant, executable, output, extra,
        );
    }
    if plant && !run {
        return Err("--plant needs --run or --walk".into());
    }
    let root = Path::new(&git(&workspace, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let prefix = workspace.strip_prefix(&root)?.to_owned();
    let history = git(
        &root,
        &[
            "rev-list",
            "--first-parent",
            "-n",
            &commits.to_string(),
            "HEAD",
        ],
    )?;
    let temp = tempfile::Builder::new().prefix("sieve-replay-").tempdir()?;
    let clone = temp.path().join("repo");
    // Logs outlive the temporary clone when a report file is written.
    let logs = match &output {
        Some(path) => Path::new(&format!("{path}.logs")).to_owned(),
        None => temp.path().join("logs"),
    };
    fs::create_dir_all(&logs)?;
    git(
        temp.path(),
        &[
            "clone",
            "-q",
            "--shared",
            "--no-checkout",
            root.to_str().ok_or("Non-UTF-8 path")?,
            "repo",
        ],
    )?;
    let clone_workspace = clone.join(&prefix);
    let mut executable_args = Vec::new();
    if let Some(executable) = &executable {
        executable_args = vec!["--executable", executable.as_str()];
    }
    let mut records = Vec::new();
    let mut installed = None;
    for commit in history.lines() {
        let parent = match git(&root, &["rev-parse", &format!("{commit}^")]) {
            Ok(parent) => parent,
            Err(_) => continue,
        };
        let subject = git(&root, &["log", "-1", "--format=%s", commit])?;
        let short = &commit[..commit.len().min(10)];
        eprintln!("replay {short} {subject}");
        let mut record = json!({"commit": commit, "subject": subject});
        // The configured parent, then the commit's tree with the same configuration.
        let prepared = git(&clone, &["checkout", "-q", "--detach", "-f", &parent])
            .and_then(|_| git(&clone, &["clean", "-fdxq", "-e", "node_modules"]))
            .and_then(|_| configure(&clone, &clone_workspace, &mut config, true))
            .and_then(|base| {
                git(&clone, &["read-tree", "-u", "--reset", commit])?;
                configure(&clone, &clone_workspace, &mut config, false)?;
                Ok(base)
            });
        // JavaScript dependencies of the commit, reinstalled when its lockfile changes.
        let prepared = prepared.and_then(|base| {
            if crate::js::is_js(&config.tool) {
                let lock = crate::js::lockfiles(&clone_workspace);
                if installed.as_ref() != Some(&lock) {
                    installed = None;
                    crate::js::install(&clone_workspace)?;
                    installed = Some(lock);
                }
            }
            Ok(base)
        });
        let base = match prepared {
            Ok(base) => base,
            Err(error) => {
                record["skipped"] = json!(error.to_string());
                records.push(record);
                continue;
            }
        };
        let selection_path = logs.join(format!("{short}-selection.json"));
        let mut selected_args = vec!["--base", base.as_str()];
        selected_args.extend(&executable_args);
        let selection_arg = selection_path.to_str().ok_or("Non-UTF-8 path")?;
        selected_args.extend(["--output", selection_arg]);
        if selection_path.try_exists()? {
            fs::remove_file(&selection_path)?;
        }
        if run {
            let mut full_args = vec!["--full"];
            full_args.extend(&executable_args);
            let full_log = logs.join(format!("{short}-full.log"));
            let full = execute(
                &clone,
                &clone_workspace,
                &config,
                &full_args,
                &extra,
                &full_log,
            )?;
            let selected_log = logs.join(format!("{short}-selected.log"));
            let mut selected = execute(
                &clone,
                &clone_workspace,
                &config,
                &selected_args,
                &extra,
                &selected_log,
            )?;
            // Refined by class-level analysis during the run.
            record["selection"] = read_selection(&selection_path, &mut selected);
            record["missed"] = json!(timing::missed(&full, &selected));
            record["inconclusive"] = json!(full.inconclusive() || selected.inconclusive());
            record["full"] = json!(full);
            record["full"]["log"] = json!(full_log);
            record["selected"] = json!(selected);
            record["selected"]["log"] = json!(selected_log);
            if let Some(skipped) = skip_plant(plant, &full) {
                record["planted"] = skipped;
            } else if plant {
                // The planted bug sits in the commit's own changed code: a selection that
                // follows the change must run a test it breaks whenever the full suite does.
                record["planted"] = match changed_code(&root, &prefix, commit)? {
                    Some(region) => {
                        let attempt = std::cell::Cell::new(0);
                        let mut planted_run = |args: &[&str], kind: &str| {
                            attempt.set(attempt.get() + 1);
                            let log =
                                logs.join(format!("{short}-planted-{kind}-{}.log", attempt.get()));
                            execute(&clone, &clone_workspace, &config, args, &extra, &log)
                        };
                        let mut planted_args = vec!["--base", base.as_str()];
                        planted_args.extend(&executable_args);
                        let mut reference_args = vec!["--full"];
                        reference_args.extend(&executable_args);
                        let cell = std::cell::RefCell::new(&mut planted_run);
                        crate::catalog::plant(
                            &clone_workspace,
                            &region,
                            &mut crate::catalog::Journal::default(),
                            &mut |_| (cell.borrow_mut())(&planted_args, "selected"),
                            &mut |_| (cell.borrow_mut())(&reference_args, "full"),
                        )?
                    }
                    None => json!({"mutant": null, "reason": "no changed main source"}),
                };
            }
        } else {
            let select = Command::new(env::current_exe()?)
                .arg("select")
                .arg("--workspace")
                .arg(&clone_workspace)
                .args(&selected_args)
                .arg("--")
                .args(&extra)
                .output()?;
            if select.status.success() {
                record["selection"] = serde_json::from_slice(&fs::read(&selection_path)?)?;
            } else {
                record["skipped"] = json!(String::from_utf8_lossy(&select.stderr).trim());
            }
        }
        records.push(record);
    }
    let replayed: Vec<&Value> = records
        .iter()
        .filter(|r| r.get("skipped").is_none())
        .collect();
    let count = |mode: &str| {
        replayed
            .iter()
            .filter(|r| r["selection"]["mode"] == mode)
            .count()
    };
    let sum = |run: &str, key: &str| -> f64 {
        replayed.iter().filter_map(|r| r[run][key].as_f64()).sum()
    };
    let missed: usize = replayed
        .iter()
        .flat_map(|r| [&r["missed"], &r["planted"]["missed"]])
        .filter_map(|m| m.as_array().map(Vec::len))
        .sum();
    let mut summary = json!({
        "commits": records.len(), "replayed": replayed.len(),
        "modes": {"ALL": count("ALL"), "MODULES": count("MODULES"), "SUBSET": count("SUBSET"), "NONE": count("NONE")},
    });
    if run {
        summary["full_seconds"] = json!(sum("full", "seconds"));
        summary["selected_seconds"] = json!(sum("selected", "seconds"));
        summary["full_cases"] = json!(sum("full", "cases"));
        summary["selected_cases"] = json!(sum("selected", "cases"));
        summary["missed_failures"] = json!(missed);
        if plant {
            let planted: Vec<&Value> = replayed.iter().filter_map(|r| r.get("planted")).collect();
            summary["planted"] = json!({
                "exercised": planted.iter().filter(|p| p["mutant"].is_string()).count(),
                "detected": planted.iter().filter(|p| p["detected"] == true).count(),
                "missed": planted.iter().filter(|p| p["missed"].as_array().is_some_and(|m| !m.is_empty())).count(),
            });
        }
        summary["inconclusive_runs"] = json!(replayed
            .iter()
            .filter(|r| r["inconclusive"] == true)
            .count());
    }
    let report = json!({
        "workspace": workspace, "tool": config.tool, "class_level": config.class_level,
        "extra_build_args": extra, "summary": summary, "records": records,
    });
    write_report(&report, output.as_deref())?;
    Ok(u8::from(missed > 0))
}

/// New-side line ranges (0-based, inclusive) of a unified diff's hunks.
fn hunks(diff: &str) -> Vec<(usize, usize)> {
    diff.lines()
        .filter_map(|l| l.strip_prefix("@@ "))
        .filter_map(|l| l.split(' ').find(|p| p.starts_with('+')))
        .filter_map(|range| {
            let mut parts = range[1..].split(',');
            let start: usize = parts.next()?.parse().ok()?;
            let count: usize = parts.next().map_or(Some(1), |c| c.parse().ok())?;
            (count > 0 && start > 0).then(|| (start - 1, start + count - 2))
        })
        .collect()
}

/// The first changed range in a main Java or Kotlin source of `commit`, workspace-relative.
fn changed_code(
    root: &Path,
    prefix: &Path,
    commit: &str,
) -> Result<Option<crate::catalog::Region>> {
    let parent = format!("{commit}^");
    let listing = git(
        root,
        &[
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--name-status",
            &parent,
            commit,
        ],
    )?;
    for line in listing.lines() {
        let (status, path) = line.split_once('\t').unwrap_or(("", ""));
        let relative = match Path::new(path).strip_prefix(prefix) {
            Ok(relative) => relative.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        let source = relative.ends_with(".java") || relative.ends_with(".kt");
        if !matches!(status, "M" | "A") || !source || !relative.contains("src/main/") {
            continue;
        }
        let diff = git(root, &["diff", "-U0", &parent, commit, "--", path])?;
        if let Some((start, end)) = hunks(&diff).into_iter().next() {
            return Ok(Some((relative, start, end)));
        }
    }
    Ok(None)
}

/// `--walk`: one working tree follows the commits, as a developer's checkout would.
fn walk(
    workspace: &Path,
    config: &Config,
    commits: usize,
    plant: bool,
    executable: Option<String>,
    output: Option<String>,
    extra: Vec<String>,
) -> Result<u8> {
    // The walk measures local mode, whether or not the project has switched it on yet.
    let mut config: Config = serde_json::from_value(serde_json::to_value(config)?)?;
    if !matches!(config.tool.as_str(), "maven" | "gradle") || config.modules.keys().ne(["."]) {
        return Err(
            "--walk needs a single-module Maven or Gradle project; use --run otherwise".into(),
        );
    }
    config.records = Some(true);
    let config = &config;
    let root = Path::new(&git(workspace, &["rev-parse", "--show-toplevel"])?).canonicalize()?;
    let prefix = workspace.strip_prefix(&root)?.to_owned();
    let mut history: Vec<String> = git(
        &root,
        &[
            "rev-list",
            "--first-parent",
            "-n",
            &commits.to_string(),
            "HEAD",
        ],
    )?
    .lines()
    .map(str::to_owned)
    .collect();
    history.reverse();
    let first = history.first().ok_or("No commits to walk")?;
    let start = git(&root, &["rev-parse", &format!("{first}^")])?;
    let temp = tempfile::Builder::new().prefix("sieve-walk-").tempdir()?;
    let clone = temp.path().join("repo");
    let logs = match &output {
        Some(path) => Path::new(&format!("{path}.logs")).to_owned(),
        None => temp.path().join("logs"),
    };
    fs::create_dir_all(&logs)?;
    git(
        temp.path(),
        &[
            "clone",
            "-q",
            "--shared",
            "--no-checkout",
            root.to_str().ok_or("Non-UTF-8 path")?,
            "repo",
        ],
    )?;
    fs::write(clone.join(".git/info/exclude"), "impact.json\n")?;
    let clone_workspace = clone.join(&prefix);
    let config_text = serde_json::to_string_pretty(config)? + "\n";
    let checkout = |commit: &str| -> Result<()> {
        git(&clone, &["checkout", "-q", "--detach", "-f", commit])?;
        fs::write(clone_workspace.join("impact.json"), &config_text)?;
        Ok(())
    };
    let mut runner = crate::catalog::Runner {
        workspace: &clone_workspace,
        tool: config.tool.clone(),
        executable,
        extra: extra.clone(),
        logs: logs.clone(),
        count: 0,
    };
    let mut journal = crate::catalog::Journal::default();
    checkout(&start)?;
    eprintln!("walk: warming up at {}", &start[..start.len().min(10)]);
    let warm = runner.sieve("warm-up", &["--full"])?;
    let mut records = Vec::new();
    for commit in &history {
        let short = &commit[..commit.len().min(10)];
        let subject = git(&root, &["log", "-1", "--format=%s", commit])?;
        eprintln!("walk {short} {subject}");
        let parent = format!("{commit}^");
        checkout(commit)?;
        let selection_file = temp.path().join(format!("{commit}-selection.json"));
        let selection_arg = selection_file.to_str().ok_or("Non-UTF-8 path")?;
        let mut selected = runner.sieve(
            &format!("{short}-selected"),
            &["--base", &parent, "--output", selection_arg],
        )?;
        let selection = read_selection(&selection_file, &mut selected);
        let native = runner.native(&format!("{short}-native"))?;
        let missed = timing::missed(&native, &selected);
        let mut record = json!({
            "commit": commit, "subject": subject,
            "selection": {"mode": selection["mode"], "tests": selection["tests"], "reason": selection["reason"],
                          "changed": selection["changed"], "skipped_methods": selection["skipped_methods"]},
            "clean": selection["reason"].as_str().is_some_and(|r| r.contains("clean:")),
            "inconclusive": native.inconclusive() || selected.inconclusive(),
            "selected": selected, "native": native, "missed": missed,
        });
        if let Some(skipped) = skip_plant(plant, &native) {
            record["planted"] = skipped;
        } else if plant {
            let planted = match changed_code(&root, &prefix, commit)? {
                Some(region) => {
                    let cell = std::cell::RefCell::new(&mut runner);
                    let mut chosen = |tag: &str| {
                        cell.borrow_mut().sieve(
                            &format!("{short}-planted-selected {tag}"),
                            &["--base", &parent],
                        )
                    };
                    let mut full = |tag: &str| {
                        cell.borrow_mut()
                            .native(&format!("{short}-planted-native {tag}"))
                    };
                    let result = crate::catalog::plant(
                        &clone_workspace,
                        &region,
                        &mut journal,
                        &mut chosen,
                        &mut full,
                    );
                    result?
                }
                None => json!({"mutant": null, "reason": "no changed main source"}),
            };
            runner.sieve(&format!("{short}-settle"), &["--base", &parent])?;
            record["planted"] = planted;
        }
        records.push(record);
    }
    let sum = |key: &str| -> f64 {
        records
            .iter()
            .filter_map(|r| r[key]["seconds"].as_f64())
            .sum()
    };
    let mut phases: std::collections::BTreeMap<String, f64> = Default::default();
    for record in &records {
        for (name, seconds) in record["selected"]["phases"]
            .as_object()
            .into_iter()
            .flatten()
        {
            *phases.entry(name.clone()).or_default() += seconds.as_f64().unwrap_or(0.0);
        }
    }
    let count = |key: &str| -> usize {
        records
            .iter()
            .filter_map(|r| r[key].as_array().map(Vec::len))
            .sum()
    };
    let planted_missed: usize = records
        .iter()
        .filter_map(|r| r["planted"]["missed"].as_array().map(Vec::len))
        .sum();
    let missed = count("missed") + planted_missed;
    let mode = |m: &str| {
        records
            .iter()
            .filter(|r| r["selection"]["mode"] == m)
            .count()
    };
    let summary = json!({
        "commits": records.len(),
        "modes": {"ALL": mode("ALL"), "SUBSET": mode("SUBSET"), "NONE": mode("NONE")},
        "cleans": records.iter().filter(|r| r["clean"] == true).count(),
        "sieve_seconds": sum("selected"),
        "sieve_phases": phases,
        "native_seconds": sum("native"),
        "planted_detected": records.iter().filter(|r| r["planted"]["detected"] == true).count(),
        "missed_failures": missed,
        "inconclusive_runs": records.iter().filter(|r| r["inconclusive"] == true).count(),
    });
    let report = json!({
        "workspace": workspace, "mode": "walk", "extra_build_args": extra,
        "warm_up": warm, "summary": summary, "records": records,
    });
    write_report(&report, output.as_deref())?;
    Ok(u8::from(missed > 0))
}

#[cfg(test)]
mod tests {
    use super::markdown;
    use serde_json::json;

    #[test]
    fn source_feedback_keeps_slow_fallbacks_but_not_empty_cold_or_failed_pairs() {
        let pair = |path: &str, mode: &str, seconds: u32| {
            json!({
                "selection": {"mode": mode, "changed": [path]},
                "inconclusive": false, "missed": [],
                "full": {"exit": 0, "cases": 10, "seconds": 1200, "failed": []},
                "selected": {"exit": 0, "cases": 2, "seconds": seconds, "failed": []}
            })
        };
        let source = "module/src/main/kotlin/Foo.kt";
        let mut cold = pair(source, "SUBSET", 1);
        cold["full"]["cold_start"] = json!({"artifacts": 1});
        let mut empty = pair(source, "SUBSET", 2);
        empty["selected"]["cases"] = json!(0);
        let mut failed = pair(source, "SUBSET", 3);
        for key in ["full", "selected"] {
            failed[key]["failed"] = json!(["FooTest"]);
        }
        let report = markdown(&json!({
            "summary": {"full_seconds": 7200},
            "records": [pair(source, "SUBSET", 300), pair("src/main/java/Foo.java", "ALL", 1300),
                        pair("src/test/java/Test.java", "SUBSET", 5), cold, empty, failed]
        }));
        assert!(report.contains("2 pairs. Median feedback time: full 1200.0 s → selected 800.0 s; slower selected runs: 1."));
        assert!(report.contains("selected ≤5 min: 1 of 2 eligible pairs"));
    }

    #[test]
    fn hunks_give_new_side_lines() {
        let diff = "@@ -3,0 +4,2 @@\n+a\n+b\n@@ -10 +12 @@\n-x\n+y\n@@ -20,2 +21,0 @@\n-z\n";
        assert_eq!(super::hunks(diff), [(3, 4), (11, 11)]);
    }

    #[test]
    fn preview_reports_skipped_commits_without_implying_measurements() {
        let report = markdown(&json!({"summary": {}, "records": [
            {"selection": {"mode": "ALL"}},
            {"selection": {"mode": "NONE"}},
            {"skipped": "old module is missing"}
        ]}));
        assert!(report.contains("Recorded commits: 3; replayed: 2; skipped: 1."));
        assert!(report.contains("Preview only: no builds ran"));
        assert!(report.contains("| ALL | 1 |"));
        assert!(report.contains("| NONE | 1 |"));
        assert!(!report.contains("saved"));
        assert!(!report.contains("fallback"));
        assert!(report.contains("| Reason unavailable | 1 |"));
    }

    #[test]
    fn full_selection_reasons_are_counted_and_escaped() {
        let reason = "Build input: [pom|<xml>]\n&config";
        let report = markdown(&json!({"summary": {}, "records": [
            {"selection": {"mode": "ALL", "reason": reason}},
            {"selection": {"mode": "ALL", "reason": reason}},
            {"selection": {"mode": "SUBSET", "reason": "source edit"}}
        ]}));
        assert!(report.contains("Full-suite selection reasons:"));
        assert!(report.contains(r"| Build input: \[pom\|\<xml\>\] \&config | 2 |"));
        assert!(!report.contains("source edit"));
    }

    #[test]
    fn measured_report_excludes_unusable_pairs_and_distinguishes_failure_evidence() {
        let report = markdown(&json!({
            "summary": {"full_seconds": 320, "missed_failures": 2},
            "records": [
                {"selection": {"mode": "SUBSET"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 10, "failed": ["a:Test"]},
                 "selected": {"seconds": 4, "failed": ["a:Test"]}},
                {"selection": {"mode": "ALL"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 10, "failed": []}, "selected": {"seconds": 12}},
                {"selection": {"mode": "NONE"}, "inconclusive": true, "missed": ["report error"],
                 "full": {"seconds": 100, "failed": []}, "selected": {"seconds": 1}},
                {"selection": {"mode": "NONE"}, "inconclusive": false, "missed": ["a:Test"],
                 "full": {"seconds": 100, "failed": ["a:Test"]}, "selected": {"seconds": 1}},
                {"selection": {"mode": "MODULES"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 100, "failed": []}, "selected": {"seconds": -1}},
                {"selection": {"mode": "MODULES"}, "inconclusive": false, "missed": []},
                {"selection": {"mode": "SUBSET"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 50, "failed": []},
                 "selected": {"seconds": 1, "failed": ["a:OtherTest"]}},
                {"skipped": "missing module"}
            ]
        }));
        assert!(report.contains("Compared commits: 6; inconclusive: 1; usable timing pairs: 2."));
        assert!(report.contains("| SUBSET | 2 | 1 | 10.0 | 4.0 | 6.0 |"));
        assert!(report.contains("| ALL | 1 | 1 | 10.0 | 12.0 | -2.0 |"));
        assert!(report.contains("full 20.0 s → selected 16.0 s; saved 4.0 s (20.0%)"));
        assert!(report.contains("Excluded from savings: 5 replayed commits"));
        assert!(report.contains("Observed full runs with test failures: 2; all reported failures reproduced by selection: 1."));
        assert!(report.contains("1 failing full runs were not fully reproduced"));
        assert!(report.contains("Selected runs with failures absent from the full run: 1."));
        assert!(report.contains("Missed failures or validation problems: 2"));
    }

    #[test]
    fn walk_reports_native_timing_and_planted_evidence_separately() {
        let report = markdown(&json!({
            "mode": "walk", "warm_up": {"seconds": 1000},
            "summary": {"missed_failures": 1},
            "records": [
                {"selection": {"mode": "NONE"}, "inconclusive": false, "missed": [],
                 "native": {"seconds": 8, "failed": []}, "selected": {"seconds": 0},
                 "planted": {"mutant": "return false", "detected": true,
                             "inconclusive": false, "missed": []}},
                {"selection": {"mode": "ALL"}, "inconclusive": true, "missed": ["terminated"],
                 "native": {"seconds": 9, "failed": []}, "selected": {"seconds": 9},
                 "planted": {"mutant": "return true", "detected": true,
                             "inconclusive": true, "missed": ["terminated"]}},
                {"selection": {"mode": "ALL"}, "inconclusive": true, "missed": ["terminated"],
                 "native": {"seconds": 9, "failed": []}, "selected": {"seconds": 9},
                 "planted": {"mutant": null}}
            ]
        }));
        assert!(report.contains("full 8.0 s → selected 0.0 s; saved 8.0 s (100.0%)"));
        assert!(report.contains("The full reference is the native build"));
        assert!(report.contains("No observed full-suite test failures in this history window"));
        assert!(report.contains("Planted bugs: 2 exercised; 2 caused full-suite test failures; 1 fully reproduced by selection; 1 inconclusive."));
        assert!(report.contains("do not establish safety for future changes"));
    }

    #[test]
    fn pairs_with_unequal_caches_stay_out_of_savings() {
        let warm =
            json!({"artifacts": 0, "artifact_bytes": 0, "images": 0, "image_pull_seconds": 0.0});
        let report = markdown(&json!({
            "summary": {"full_seconds": 1, "missed_failures": 0},
            "records": [
                {"selection": {"mode": "SUBSET"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 10, "failed": [], "cold_start": warm},
                 "selected": {"seconds": 4, "failed": [], "cold_start": warm}},
                // The selected run ran first and pulled the image the full run reused.
                {"selection": {"mode": "SUBSET"}, "inconclusive": false, "missed": [],
                 "full": {"seconds": 10, "failed": [], "cold_start": warm},
                 "selected": {"seconds": 27, "failed": [],
                              "cold_start": {"artifacts": 3, "artifact_bytes": 2_500_000,
                                             "images": 1, "image_pull_seconds": 15.0}}}
            ]
        }));
        assert!(report.contains("usable timing pairs: 1."), "{report}");
        assert!(
            report.contains("full 10.0 s → selected 4.0 s; saved 6.0 s"),
            "{report}"
        );
        assert!(
            report.contains("Unequal caches: in 1 pairs a run fetched what the other reused (3 artifacts, 2.5 MB, 1 container images in all)"),
            "{report}"
        );
    }
}
