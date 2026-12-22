//! Native Maven and Gradle test-report parsing, shared by execution and verification.
use crate::Result;
use quick_xml::{events::Event, Reader};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

/// Module/suite/class, native test name and outcome. Keep components separate:
/// parameterized test names can contain arbitrary punctuation.
pub(crate) type FailedCase = (String, String, &'static str);

#[derive(Default, Serialize)]
pub(crate) struct Reports {
    pub(crate) executed: BTreeSet<String>,
    pub(crate) failed: BTreeSet<String>,
    #[serde(skip)]
    pub(crate) failed_cases: BTreeSet<FailedCase>,
    #[serde(skip)]
    pub(crate) flaky_cases: BTreeSet<String>,
    /// Names reported both passed and failed: a retry when the build succeeded, otherwise
    /// separate tests sharing a name.
    #[serde(skip)]
    pub(crate) mixed_cases: BTreeSet<String>,
    pub(crate) errors: BTreeSet<String>,
    pub(crate) skipped: BTreeSet<String>,
    pub(crate) cases: usize,
    /// Classes from well-formed reports whose declared totals match every testcase.
    /// Receipts require this stronger evidence; ordinary summaries accept older reports.
    #[serde(skip)]
    pub(crate) completed: BTreeSet<String>,
    #[serde(skip)]
    incomplete: BTreeSet<String>,
    /// How often each test name passed, failed and ended in an error.
    #[serde(skip)]
    seen: BTreeMap<(String, String), [usize; 3]>,
}

/// A test name without what differs between two runs of the same test: the identity hash of
/// `Object.toString()` (`Money@1b2c3d`) and the generated name of a lambda class.
fn stable_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut rest = name;
    while let Some(at) = rest.find('@') {
        let (before, after) = (&rest[..at], &rest[at + 1..]);
        let hash = after
            .find(|c: char| !matches!(c, '0'..='9' | 'a'..='f'))
            .unwrap_or(after.len());
        let ends = !after[hash..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
        let object =
            before.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | ';'));
        if object && ends && (1..=8).contains(&hash) {
            // `Rule$$Lambda$14/0x000001f0` or `Rule$$Lambda/0x000001f0`, by JDK version.
            let lambda = before.rfind("$$Lambda").filter(|&l| {
                before[l + 2..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '$' | '/'))
            });
            out.push_str(lambda.map_or(before, |l| &before[..l + "$$Lambda".len()]));
            out.push_str("@*");
            rest = &after[hash..];
        } else {
            out.push_str(before);
            out.push('@');
            rest = after;
        }
    }
    out + rest
}

fn parse_report(path: &Path, prefix: &str, reports: &mut Reports) -> Result<()> {
    let mut reader = Reader::from_file(path)?;
    reader.config_mut().expand_empty_elements = true;
    let mut buffer = Vec::new();
    let mut case = None;
    let mut depth = 0usize;
    let (mut failed, mut skipped, mut error) = (false, false, false);
    let mut root_seen = false;
    let mut expected = None;
    let mut totals = [0usize; 4];
    let mut identities = BTreeSet::new();
    loop {
        let event = reader.read_event_into(&mut buffer)?;
        match &event {
            Event::Start(tag) => {
                if depth == 0 {
                    if root_seen || !matches!(tag.name().as_ref(), b"testsuite" | b"testsuites") {
                        return Err("Expected a single testsuite/testsuites XML root".into());
                    }
                    root_seen = true;
                    if tag.name().as_ref() == b"testsuite" {
                        let mut declared = Vec::new();
                        for key in [b"tests".as_slice(), b"failures", b"errors", b"skipped"] {
                            let value = tag.try_get_attribute(key)?.and_then(|value| {
                                std::str::from_utf8(&value.value)
                                    .ok()?
                                    .parse::<usize>()
                                    .ok()
                            });
                            if let Some(value) = value {
                                declared.push(value);
                            }
                        }
                        expected = <[usize; 4]>::try_from(declared).ok();
                    }
                }
                depth += 1;
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or("Unexpected XML closing tag")?,
            Event::Eof if depth != 0 => return Err("Truncated XML report".into()),
            _ => {}
        }
        match event {
            Event::Start(tag) if tag.name().as_ref() == b"testcase" => {
                if case.is_some() {
                    return Err("Nested testcase in XML report".into());
                }
                let class = tag
                    .try_get_attribute(b"classname")?
                    .ok_or("Testcase missing classname")?
                    .decode_and_unescape_value(reader.decoder())?
                    .into_owned();
                let id = format!("{prefix}:{class}");
                let name = stable_name(
                    &tag.try_get_attribute(b"name")?
                        .ok_or("Testcase missing name")?
                        .decode_and_unescape_value(reader.decoder())?,
                );
                if class.is_empty() {
                    return Err("Empty test class in XML reports".into());
                }
                // Parameterized and dynamic tests may share a name or have none. Such a class
                // cannot back a receipt, which identifies each test by its name.
                let key = (id.clone(), name.clone());
                if name.is_empty() || reports.seen.contains_key(&key) {
                    reports.incomplete.insert(id.clone());
                }
                reports.seen.entry(key).or_default();
                case = Some((id, name));
                (failed, skipped, error) = (false, false, false);
            }
            Event::Start(tag) => match (tag.name().as_ref(), &case) {
                (b"flakyFailure" | b"flakyError", Some((id, name))) => {
                    reports.flaky_cases.insert(format!("{id}#{name}"));
                    reports.incomplete.insert(id.clone());
                }
                (b"failure", Some(_)) => failed = true,
                (b"error", Some(_)) => {
                    failed = true;
                    error = true;
                }
                (b"skipped", Some(_)) => skipped = true,
                _ => {}
            },
            Event::End(tag) if tag.name().as_ref() == b"testcase" => {
                let (id, name) = case.take().ok_or("Unexpected testcase end")?;
                identities.insert(id.clone());
                totals[0] += 1;
                totals[1] += usize::from(failed && !error);
                totals[2] += usize::from(error);
                totals[3] += usize::from(skipped);
                if error {
                    reports.errors.insert(id.clone());
                }
                if skipped {
                    reports.skipped.insert(id);
                } else {
                    reports.cases += 1;
                    reports.executed.insert(id.clone());
                    let runs = reports.seen.entry((id.clone(), name.clone())).or_default();
                    runs[usize::from(failed) + usize::from(error)] += 1;
                    let [passed, failures, errors] = *runs;
                    if passed > 0 && failures + errors > 0 {
                        reports.mixed_cases.insert(format!("{id}#{name}"));
                    }
                    if failed {
                        // Count failures sharing a name: losing one of them is a miss.
                        let (outcome, count) = if error {
                            ("error", errors)
                        } else {
                            ("failure", failures)
                        };
                        let name = match count {
                            1 => name,
                            _ => format!("{name} [failure {count} of this name]"),
                        };
                        reports.failed_cases.insert((id.clone(), name, outcome));
                        reports.failed.insert(id);
                    }
                }
            }
            Event::Eof => {
                if case.is_some() || !root_seen {
                    return Err("Truncated XML testcase".into());
                }
                break;
            }
            _ => {}
        }
        buffer.clear();
    }
    if expected == Some(totals) && totals[0] > 0 {
        reports.completed.extend(identities);
    } else {
        reports.incomplete.extend(identities);
    }
    reports
        .completed
        .retain(|id| !reports.incomplete.contains(id));
    Ok(())
}

pub(crate) fn read_reports(workspace: &Path, tool: &str) -> Result<Reports> {
    if crate::js::is_js(tool) {
        return crate::js::read_results(workspace);
    }
    let mut reports = Reports::default();
    for (prefix, path) in report_files(workspace, tool)? {
        parse_report(&path, &prefix, &mut reports)?;
    }
    Ok(reports)
}

/// Clear precisely the reports that execution will read, including included plugin builds.
pub(crate) fn clear_native_reports(workspace: &Path, tool: &str) -> Result<()> {
    let root = workspace.canonicalize()?;
    let files = report_files(workspace, tool)?;
    for (_, path) in &files {
        if !path.canonicalize()?.starts_with(&root) {
            return Err(
                format!("Native report is outside the workspace: {}", path.display()).into(),
            );
        }
    }
    for (_, path) in files {
        fs::remove_file(path)?;
    }
    Ok(())
}

/// What a test class cost in the reports of the last build: executed test cases and seconds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, serde::Deserialize)]
pub(crate) struct Cost {
    pub(crate) cases: usize,
    pub(crate) seconds: f64,
}

/// Costs per top-level test class (binary name without nested parts): the executed
/// `testcase` elements, since Surefire's suite totals leave out `@Nested` classes, and the
/// outermost suite's time, which includes class setup such as starting a Spring context.
/// Gradle reports nested classes separately; they add to their outer class. With `by_module`,
/// a class outside the workspace's root module is named `module:class`.
pub(crate) fn class_costs(
    workspace: &Path,
    tool: &str,
    by_module: bool,
) -> Result<BTreeMap<String, Cost>> {
    let mut costs: BTreeMap<String, Cost> = BTreeMap::new();
    for (prefix, path) in report_files(workspace, tool)? {
        let mut reader = Reader::from_file(&path)?;
        let mut buffer = Vec::new();
        let mut suite = None;
        let mut seconds = 0.0;
        // Per test case, unless skipped: its class and its own seconds.
        let mut cases: Vec<(String, f64)> = Vec::new();
        let mut in_case = false;
        let top = |name: &str| name.split('$').next().unwrap_or(name).to_owned();
        loop {
            let event = reader.read_event_into(&mut buffer)?;
            match &event {
                Event::Start(tag) | Event::Empty(tag) => {
                    let attribute = |name: &[u8]| -> Result<String> {
                        Ok(match tag.try_get_attribute(name)? {
                            Some(value) => {
                                value.decode_and_unescape_value(reader.decoder())?.into()
                            }
                            None => String::new(),
                        })
                    };
                    let time = || -> Result<f64> {
                        let time = attribute(b"time")?.replace(',', "");
                        Ok(time.parse::<f64>().unwrap_or(0.0))
                    };
                    match tag.name().as_ref() {
                        b"testsuite" if suite.is_none() => {
                            suite = Some(top(&attribute(b"name")?));
                            seconds = time()?;
                        }
                        b"testcase" => {
                            cases.push((top(&attribute(b"classname")?), time()?));
                            in_case = matches!(event, Event::Start(_));
                        }
                        b"skipped" if in_case => {
                            cases.pop();
                            in_case = false;
                        }
                        _ => {}
                    }
                }
                Event::End(tag) if tag.name().as_ref() == b"testcase" => in_case = false,
                Event::Eof => break,
                _ => {}
            }
            buffer.clear();
        }
        let Some(suite) = suite.filter(|c| !c.is_empty()) else {
            continue;
        };
        let module = prefix.rsplit_once(':').map_or(".", |(module, _)| module);
        let mut add = |class: String, cases: usize, seconds: f64| {
            let class = match by_module && module != "." {
                true => format!("{module}:{class}"),
                false => class,
            };
            let cost = costs.entry(class).or_default();
            cost.cases += cases;
            cost.seconds += seconds;
        };
        // Surefire reports a TestNG run as one suite named after no class.
        if suite == "TestSuite" && cases.iter().any(|(class, _)| *class != suite) {
            for (class, seconds) in cases {
                add(class, 1, seconds);
            }
        } else {
            add(suite, cases.len(), seconds);
        }
    }
    Ok(costs)
}

/// Every native XML report below the workspace, with its `module:suite` prefix. A module is
/// any directory outside sources and build output, at any depth: `services/orders`.
fn report_files(workspace: &Path, tool: &str) -> Result<Vec<(String, PathBuf)>> {
    let maven = match tool {
        "maven" => true,
        "gradle" => false,
        _ => return Err(format!("Unknown build tool: {tool}").into()),
    };
    let mut files = Vec::new();
    let mut pending = vec![(".".to_owned(), workspace.to_path_buf())];
    while let Some((module, dir)) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if entry.file_type()?.is_dir()
                && !name.starts_with('.')
                && !matches!(name.as_str(), "src" | "target" | "build" | "node_modules")
            {
                let child = match module.as_str() {
                    "." => name,
                    module => format!("{module}/{name}"),
                };
                pending.push((child, entry.path()));
            }
        }
        let mut folders = Vec::new();
        if maven {
            for (suite, folder) in [
                ("unit", "surefire-reports"),
                ("integration", "failsafe-reports"),
            ] {
                folders.push((suite.to_owned(), dir.join("target").join(folder)));
            }
        } else {
            let base = dir.join("build/test-results");
            if base.is_dir() {
                for entry in fs::read_dir(base)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let suite = match name.as_str() {
                            "test" => "unit",
                            "integrationTest" => "integration",
                            _ => &name,
                        };
                        folders.push((suite.to_owned(), entry.path()));
                    }
                }
            }
        }
        for (suite, folder) in folders {
            if !folder.exists() {
                continue;
            }
            for entry in fs::read_dir(folder)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("TEST-") && name.ends_with(".xml") {
                    files.push((format!("{module}:{suite}"), entry.path()));
                }
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_differ_only_by_what_the_test_is() {
        for (name, stable) in [
            ("[1] Money@1b2c3d, 5", "[1] Money@*, 5"),
            ("a.B$C@0", "a.B$C@*"),
            ("[I@7f, [La.B;@12ab34cd]", "[I@*, [La.B;@*]"),
            ("r = a.R$$Lambda$14/0x00007f01@1a", "r = a.R$$Lambda@*"),
            (
                "a.R$$Lambda/0x01f0@1a, a.R$$Lambda/0x02@2b",
                "a.R$$Lambda@*, a.R$$Lambda@*",
            ),
            // Not an identity hash: a longer word, too many digits, or no object before it.
            (
                "@Test a@face_x é b@123456789 @ab @",
                "@Test a@face_x é b@123456789 @ab @",
            ),
        ] {
            assert_eq!(stable_name(name), stable);
        }
    }

    #[test]
    fn tests_sharing_a_name_are_counted_and_leave_no_receipt() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = temp.path().join("target/surefire-reports");
        fs::create_dir_all(&directory)?;
        let read = |cases: &[(&str, &str)]| -> Result<Reports> {
            let cases_xml: String = cases
                .iter()
                .map(|(name, body)| {
                    format!("<testcase classname=\"T\" name=\"{name}\">{body}</testcase>")
                })
                .collect();
            let failures = cases.iter().filter(|(_, body)| !body.is_empty()).count();
            fs::write(
                directory.join("TEST-T.xml"),
                format!("<testsuite tests=\"{}\" failures=\"{failures}\" errors=\"0\" skipped=\"0\">{cases_xml}</testsuite>", cases.len()),
            )?;
            read_reports(temp.path(), "maven")
        };
        let green = read(&[("one", ""), ("one", ""), ("", "")])?;
        assert_eq!((green.cases, green.failed.len()), (3, 0));
        assert!(green.completed.is_empty() && green.mixed_cases.is_empty());
        assert!(!read(&[("one", ""), ("two", "")])?.completed.is_empty());
        let both = read(&[("A@1f", "<failure/>"), ("A@2e", "<failure/>")])?;
        let one = read(&[("A@3d", "<failure/>"), ("A@4c", "")])?;
        assert_eq!(both.failed_cases.difference(&one.failed_cases).count(), 1);
        assert!(both.mixed_cases.is_empty());
        assert_eq!(one.mixed_cases.len(), 1);
        Ok(())
    }

    #[test]
    fn clearing_reports_covers_nested_builds_without_removing_other_outputs() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let directory = temp
            .path()
            .join("tools/conventions/build/test-results/test");
        fs::create_dir_all(&directory)?;
        fs::write(directory.join("TEST-Plugin.xml"), "stale")?;
        fs::write(directory.join("other-output"), "keep")?;
        clear_native_reports(temp.path(), "gradle")?;
        assert!(!directory.join("TEST-Plugin.xml").exists());
        assert!(directory.join("other-output").is_file());
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn clearing_reports_refuses_linked_outputs_outside_the_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        let directory = outside.path().join("test-results/test");
        fs::create_dir_all(&directory)?;
        let report = directory.join("TEST-Outside.xml");
        fs::write(&report, "do not delete")?;
        std::os::unix::fs::symlink(outside.path(), temp.path().join("build"))?;
        assert!(clear_native_reports(temp.path(), "gradle").is_err());
        assert_eq!(fs::read_to_string(report)?, "do not delete");
        Ok(())
    }
}
