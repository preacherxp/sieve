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
    pub(crate) errors: BTreeSet<String>,
    pub(crate) skipped: BTreeSet<String>,
    pub(crate) cases: usize,
    /// Classes from well-formed reports whose declared totals match every testcase.
    /// Receipts require this stronger evidence; ordinary summaries accept older reports.
    #[serde(skip)]
    pub(crate) completed: BTreeSet<String>,
    #[serde(skip)]
    incomplete: BTreeSet<String>,
    #[serde(skip)]
    seen: BTreeSet<(String, String)>,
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
                let name = tag
                    .try_get_attribute(b"name")?
                    .ok_or("Testcase missing name")?
                    .decode_and_unescape_value(reader.decoder())?
                    .into_owned();
                if class.is_empty()
                    || name.is_empty()
                    || !reports.seen.insert((id.clone(), name.clone()))
                {
                    return Err("Empty or duplicate test identity in XML reports".into());
                }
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
                    if failed {
                        reports.failed_cases.insert((
                            id.clone(),
                            name,
                            if error { "error" } else { "failure" },
                        ));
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
/// Gradle reports nested classes separately; they add to their outer class.
pub(crate) fn class_costs(workspace: &Path, tool: &str) -> Result<BTreeMap<String, Cost>> {
    let mut costs: BTreeMap<String, Cost> = BTreeMap::new();
    for (_, path) in report_files(workspace, tool)? {
        let mut reader = Reader::from_file(&path)?;
        let mut buffer = Vec::new();
        let mut class = None;
        let (mut cases, mut seconds) = (0, 0.0);
        let (mut in_case, mut skipped) = (false, false);
        loop {
            match reader.read_event_into(&mut buffer)? {
                Event::Start(tag) | Event::Empty(tag)
                    if tag.name().as_ref() == b"testsuite" && class.is_none() =>
                {
                    let attribute = |name: &[u8]| -> Result<String> {
                        Ok(match tag.try_get_attribute(name)? {
                            Some(value) => {
                                value.decode_and_unescape_value(reader.decoder())?.into()
                            }
                            None => String::new(),
                        })
                    };
                    let name = attribute(b"name")?;
                    class = name.split('$').next().map(str::to_owned);
                    seconds = attribute(b"time")?
                        .replace(',', "")
                        .parse::<f64>()
                        .unwrap_or(0.0);
                }
                Event::Start(tag) if tag.name().as_ref() == b"testcase" => {
                    (in_case, skipped) = (true, false);
                }
                Event::Empty(tag) if tag.name().as_ref() == b"testcase" => cases += 1,
                Event::Start(tag) | Event::Empty(tag)
                    if in_case && tag.name().as_ref() == b"skipped" =>
                {
                    skipped = true;
                }
                Event::End(tag) if tag.name().as_ref() == b"testcase" => {
                    in_case = false;
                    if !skipped {
                        cases += 1;
                    }
                }
                Event::Eof => break,
                _ => {}
            }
            buffer.clear();
        }
        if let Some(class) = class.filter(|c| !c.is_empty()) {
            let cost = costs.entry(class).or_default();
            cost.cases += cases;
            cost.seconds += seconds;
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
