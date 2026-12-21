use crate::{Config, Result};
use quick_xml::{events::Event, Reader};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
};

pub fn default_executable(workspace: &Path, tool: &str) -> String {
    let (wrapper, installed) = if tool == "maven" {
        (if cfg!(windows) { "mvnw.cmd" } else { "mvnw" }, "mvn")
    } else {
        (
            if cfg!(windows) {
                "gradlew.bat"
            } else {
                "gradlew"
            },
            "gradle",
        )
    };
    if workspace.join(wrapper).is_file() {
        workspace.join(wrapper).to_string_lossy().into_owned()
    } else {
        installed.into()
    }
}

pub const GRADLE_SCRIPT: &[u8] = include_bytes!("gradle.init.gradle");

/// The init script, at a path that stays the same between runs while its content does: a new
/// path each run would invalidate Gradle's configuration cache. A temporary file only when
/// the user cache cannot be written.
pub struct GradleScript {
    path: PathBuf,
    _temp: Option<tempfile::NamedTempFile>,
}

impl GradleScript {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

pub fn gradle_script() -> Result<GradleScript> {
    let stable = (|| -> Result<PathBuf> {
        let dir = crate::records::cache_dir()?.join("gradle");
        fs::create_dir_all(&dir)?;
        let hash = crate::bytecode::hash(GRADLE_SCRIPT);
        let path = dir.join(format!("sieve-{}.init.gradle", &hash[..16]));
        if fs::read(&path).ok().as_deref() != Some(GRADLE_SCRIPT) {
            let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
            temp.write_all(GRADLE_SCRIPT)?;
            temp.persist(&path)?;
        }
        Ok(path)
    })();
    if let Ok(path) = stable {
        return Ok(GradleScript { path, _temp: None });
    }
    let mut file = tempfile::Builder::new()
        .prefix("impact-")
        .suffix(".gradle")
        .tempfile()?;
    file.write_all(GRADLE_SCRIPT)?;
    Ok(GradleScript {
        path: file.path().to_path_buf(),
        _temp: Some(file),
    })
}

fn xml_values(xml: &str) -> Result<BTreeMap<String, Vec<String>>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut stack = Vec::new();
    let mut values: BTreeMap<String, Vec<String>> = BTreeMap::new();
    loop {
        match reader.read_event()? {
            Event::Start(tag) => stack.push(String::from_utf8(tag.local_name().as_ref().to_vec())?),
            Event::End(_) => {
                stack.pop();
            }
            Event::Text(text) => {
                let decoded = text.xml_content()?;
                values
                    .entry(stack.join("/"))
                    .or_default()
                    .push(quick_xml::escape::unescape(&decoded)?.into_owned());
            }
            Event::Eof => {
                if !stack.is_empty() {
                    return Err("Unclosed XML element".into());
                }
                break;
            }
            _ => {}
        }
    }
    Ok(values)
}

/// The effective model of `module`, and with `reactor` those of every module below it, which
/// Maven then wraps in `<projects>`.
fn effective_pom(
    workspace: &Path,
    module: &str,
    reactor: bool,
    executable: &str,
    extra: &[String],
) -> Result<String> {
    let file = tempfile::NamedTempFile::new()?;
    let mut command = Command::new(executable);
    command.current_dir(workspace).args(["-B", "-ntp"]);
    if !reactor {
        command.arg("-N");
    }
    let status = command
        .arg("-f")
        .arg(workspace.join(module).join("pom.xml"))
        .arg("org.apache.maven.plugins:maven-help-plugin:3.5.1:effective-pom")
        .arg(format!("-Doutput={}", file.path().display()))
        .args(extra)
        // Build output is a log; `select` keeps standard output for the selection.
        .stdout(std::io::stderr())
        .status()?;
    if !status.success() {
        return Err(format!("Cannot read effective Maven model for {module}").into());
    }
    Ok(fs::read_to_string(file.path())?)
}

fn coordinate(model: &BTreeMap<String, Vec<String>>) -> Result<String> {
    let group = model
        .get("project/groupId")
        .and_then(|v| v.first())
        .ok_or("Maven model missing groupId")?;
    let artifact = model
        .get("project/artifactId")
        .and_then(|v| v.first())
        .ok_or("Maven model missing artifactId")?;
    Ok(format!("{group}:{artifact}"))
}

// Byte ranges let us change only Sieve-owned values and preserve unrelated XML.
fn element_ranges(xml: &str, path: &[&str]) -> Result<Vec<(usize, usize)>> {
    let mut reader = Reader::from_str(xml);
    let mut stack: Vec<(String, usize)> = Vec::new();
    let mut ranges = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        match reader.read_event()? {
            Event::Start(tag) => stack.push((
                String::from_utf8(tag.local_name().as_ref().to_vec())?,
                start,
            )),
            Event::Empty(tag) => {
                let name = String::from_utf8(tag.local_name().as_ref().to_vec())?;
                if stack
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .chain(std::iter::once(name.as_str()))
                    .eq(path.iter().copied())
                {
                    ranges.push((start, reader.buffer_position() as usize));
                }
            }
            Event::End(_) => {
                if stack
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .eq(path.iter().copied())
                {
                    ranges.push((
                        stack.last().ok_or("Unbalanced XML")?.1,
                        reader.buffer_position() as usize,
                    ));
                }
                stack.pop().ok_or("Unbalanced XML")?;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err("Unclosed XML element".into());
    }
    Ok(ranges)
}

fn append_xml(xml: &str, path: &[&str], child: &str) -> Result<String> {
    let ranges = element_ranges(xml, path)?;
    if ranges.len() > 1 {
        return Err("Ambiguous Maven XML container".into());
    }
    let Some(&(start, end)) = ranges.first() else {
        let (name, parent) = path.split_last().ok_or("Missing XML root")?;
        return append_xml(xml, parent, &format!("<{name}>{child}</{name}>"));
    };
    let node = &xml[start..end];
    let mut result = xml.to_owned();
    if node.ends_with("/>") {
        let name = node[1..]
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .ok_or("Missing XML name")?;
        result.replace_range(end - 2..end, &format!(">{child}</{name}>"));
    } else {
        let closing = start + node.rfind("</").ok_or("Missing XML closing tag")?;
        result.insert_str(closing, child);
    }
    Ok(result)
}

fn set_xml(xml: &str, path: &[&str], value: &str) -> Result<String> {
    let (name, parent) = path.split_last().ok_or("Missing XML path")?;
    let node = format!("<{name}>{value}</{name}>");
    let ranges = element_ranges(xml, path)?;
    match ranges.as_slice() {
        [] => append_xml(xml, parent, &node),
        [(start, end)] => {
            let mut result = xml.to_owned();
            result.replace_range(*start..*end, &node);
            Ok(result)
        }
        _ => Err("Duplicate Maven configuration element".into()),
    }
}

const TEST_PLUGINS: [&str; 2] = ["maven-surefire-plugin", "maven-failsafe-plugin"];

fn check_execution_skips(xml: &str) -> Result<()> {
    // Effective models copy plugin settings into executions. Inspect declarations
    // instead, so ordinary inherited plugin configuration remains supported. Only the test
    // plugins' executions matter: other plugins' `skip` settings never skip tests.
    for (start, end) in element_ranges(xml, &["project", "build", "plugins", "plugin"])? {
        let values = xml_values(&xml[start..end])?;
        let test_plugin = values
            .get("plugin/artifactId")
            .is_some_and(|ids| ids.iter().any(|id| TEST_PLUGINS.contains(&id.as_str())));
        if test_plugin
            && values.keys().any(|key| {
                key.starts_with("plugin/executions/execution/configuration/")
                    && matches!(
                        key.rsplit('/').next(),
                        Some("skipTests" | "skipITs" | "skip")
                    )
            })
        {
            return Err("Execution-specific test skipping requires manual review; move it to plugin configuration before setup".into());
        }
    }
    Ok(())
}

/// Whether the build loads extensions through `maven.ext.class.path` itself; a second value
/// would replace its own, so Sieve's extension then stays out.
pub(crate) fn own_maven_extensions(workspace: &Path, extra: &[String]) -> bool {
    extra.iter().any(|a| a.contains("maven.ext.class.path"))
        || fs::read_to_string(workspace.join(".mvn/maven.config"))
            .is_ok_and(|c| c.contains("maven.ext.class.path"))
}

/// Whether the POMs need the skip adapter: the embedded Maven extension skips the tests of
/// modules a partial build needs, unless this build has no extension or loads its own.
pub(crate) fn maven_adapter_needed(workspace: &Path) -> bool {
    !cfg!(feature = "agent") || own_maven_extensions(workspace, &[])
}

/// The POM as a maintained setup keeps it: with the adapter where it is needed or was
/// installed before, unchanged otherwise.
pub(crate) fn maintained_pom(workspace: &Path, module: &str, xml: &str) -> Result<String> {
    if maven_adapter_needed(workspace) || xml.contains(&format!("<{}>", skip_property(module))) {
        install_maven_adapter(xml, module, true)
    } else {
        Ok(xml.to_owned())
    }
}

/// Whether an earlier `init` installed the skip adapter into the module POMs.
pub(crate) fn has_maven_adapter(config: &crate::Config, workspace: &Path) -> bool {
    config.modules.keys().any(|module| {
        fs::read_to_string(workspace.join(module).join("pom.xml"))
            .is_ok_and(|xml| xml.contains(&format!("<{}>", skip_property(module))))
    })
}

/// The property that skips a Maven module's tests. XML element names cannot hold `/`, so a
/// nested module's segments are joined with `.`.
pub(crate) fn skip_property(module: &str) -> String {
    match module {
        "." => "impact.skip.root".into(),
        module => format!("impact.skip.{}", module.replace('/', ".")),
    }
}

pub(crate) fn install_maven_adapter(xml: &str, module: &str, refresh: bool) -> Result<String> {
    check_execution_skips(xml)?;
    let property = skip_property(module);
    let mut result = xml.to_owned();
    // Migrate only the old, generated profile. Refuse custom additions instead of deleting them.
    for (start, end) in element_ranges(xml, &["project", "profiles", "profile"])?
        .into_iter()
        .rev()
    {
        let values = xml_values(&xml[start..end])?;
        if values
            .get("profile/id")
            .is_some_and(|ids| ids.iter().any(|id| id == "java-test-impact"))
        {
            if !refresh {
                return Err("A java-test-impact profile already exists; restore impact.json and use refresh".into());
            }
            if values.get("profile/activation/property/name") != Some(&vec![property.clone()])
                || values.get("profile/activation/property/value") != Some(&vec!["true".into()])
                || values.iter().any(|(key, value)| {
                    key.starts_with("profile/properties/") && value != &["true"]
                })
            {
                return Err("Review custom java-test-impact profile before migrating it".into());
            }
            if values.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "profile/id"
                        | "profile/activation/property/name"
                        | "profile/activation/property/value"
                        | "profile/properties/maven.test.skip"
                        | "profile/properties/skipTests"
                )
            }) {
                return Err("Review custom java-test-impact profile before migrating it".into());
            }
            result.replace_range(start..end, "");
        }
    }
    if !refresh && xml_values(&result)?.contains_key(&format!("project/properties/{property}")) {
        return Err("A Sieve adapter already exists; restore impact.json and use refresh".into());
    }
    // The POM's own `skipTests` wins over `-DskipTests`; default to that property, so plain
    // `mvn install -DskipTests` keeps skipping tests. Unset, it leaves tests running.
    result = set_xml(
        &result,
        &["project", "properties", &property],
        "${skipTests}",
    )?;
    let configured = format!("${{{property}}}");
    for artifact in TEST_PLUGINS {
        let mut found = false;
        for (start, end) in element_ranges(&result, &["project", "build", "plugins", "plugin"])?
            .into_iter()
            .rev()
        {
            let values = xml_values(&result[start..end])?;
            if values
                .get("plugin/artifactId")
                .is_some_and(|v| v == &[artifact])
            {
                if found {
                    return Err("Duplicate Maven test plugin".into());
                }
                found = true;
                // Replacing a project's own skip setting would silently change which tests
                // its ordinary builds run.
                if values
                    .get("plugin/configuration/skipTests")
                    .is_some_and(|v| v != &[configured.as_str()])
                {
                    return Err(format!("{artifact} already configures skipTests; review it before setup (Sieve sets it to {configured})").into());
                }
                let plugin = set_xml(
                    &result[start..end],
                    &["plugin", "configuration", "skipTests"],
                    &configured,
                )?;
                result.replace_range(start..end, &plugin);
            }
        }
        if !found {
            result = append_xml(&result, &["project", "build", "plugins"], &format!("<plugin><groupId>org.apache.maven.plugins</groupId><artifactId>{artifact}</artifactId><configuration><skipTests>${{{property}}}</skipTests></configuration></plugin>"))?;
        }
    }
    Ok(result)
}

/// Sibling modules that a module's build uses other than as dependencies: as a build plugin,
/// a plugin dependency, an annotation processor path, or an unpacked artifact, and the
/// modules whose directories its build configuration names, such as a shared OpenAPI
/// specification. A change there changes what the module builds.
fn build_uses(
    model: &BTreeMap<String, Vec<String>>,
    coordinates: &BTreeMap<String, String>,
    workspace: &Path,
    module: &str,
) -> BTreeSet<String> {
    let modules: BTreeSet<&str> = coordinates.values().map(String::as_str).collect();
    let mut uses = BTreeSet::new();
    // Plugin management only declares plugins; the modules' own plugin sections use them.
    let build = model.iter().filter(|(key, _)| {
        (key.starts_with("project/build/") || key.starts_with("project/reporting/"))
            && !key.starts_with("project/build/pluginManagement/")
    });
    for (key, values) in build.clone() {
        let Some(element) = key.strip_suffix("/artifactId") else {
            continue;
        };
        let groups = model.get(&format!("{element}/groupId"));
        for (i, artifact) in values.iter().enumerate() {
            // Without a matching group list, any group may be meant.
            let group = groups.filter(|g| g.len() == values.len()).map(|g| &g[i]);
            uses.extend(
                coordinates
                    .iter()
                    .filter(|(coordinate, _)| match group {
                        Some(group) => **coordinate == format!("{group}:{artifact}"),
                        None => coordinate.ends_with(&format!(":{artifact}")),
                    })
                    .map(|(_, module)| module.clone()),
            );
        }
    }
    let base = workspace.join(module);
    let roots = [
        workspace.to_path_buf(),
        workspace.canonicalize().unwrap_or_default(),
    ];
    for value in build.flat_map(|(_, values)| values) {
        for word in value.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
            if !word.contains('/') {
                continue;
            }
            // Lexically, as the path may not exist yet.
            let mut path = PathBuf::new();
            for part in base.join(word).components() {
                match part {
                    std::path::Component::ParentDir => {
                        path.pop();
                    }
                    std::path::Component::CurDir => {}
                    part => path.push(part),
                }
            }
            let Some(relative) = roots.iter().find_map(|root| path.strip_prefix(root).ok()) else {
                continue;
            };
            let relative = relative.to_string_lossy().replace('\\', "/");
            // The innermost module whose directory holds the path.
            let owner = modules
                .iter()
                .filter(|m| {
                    **m != "."
                        && relative
                            .strip_prefix(**m)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                })
                .max_by_key(|m| m.len());
            match owner {
                Some(owner) => {
                    uses.insert((*owner).to_owned());
                }
                None if modules.contains(".")
                    && (relative == "src" || relative.starts_with("src/")) =>
                {
                    uses.insert(".".to_owned());
                }
                None => {}
            }
        }
    }
    uses
}

/// The workspace path of a `<module>` entry of the aggregator at `parent`.
fn child_path(parent: &str, child: &str) -> Result<String> {
    let child = child.trim().trim_end_matches('/');
    let child = child.strip_prefix("./").unwrap_or(child);
    let path = match parent {
        "." => child.to_owned(),
        parent => format!("{parent}/{child}"),
    };
    if path == "." || path.ends_with(".xml") || !crate::valid_module(&path) {
        return Err(format!(
            "Automatic setup supports module directories below the workspace, not {child:?}"
        )
        .into());
    }
    Ok(path)
}

/// The module graph from the effective models: one Maven start reports the whole reactor,
/// matched to module directories by the artifact ID each module's POM declares. A module
/// whose model cannot be matched that way is read on its own.
/// Each module's effective model, by module directory, with its parsed values. Nested
/// aggregators build nothing themselves; their modules take their place.
pub(crate) type Models = BTreeMap<String, (String, BTreeMap<String, Vec<String>>)>;

fn maven_models(workspace: &Path, executable: &str, extra: &[String]) -> Result<Models> {
    let output = effective_pom(workspace, ".", true, executable, extra)?;
    let reactor: Vec<&str> = element_ranges(&output, &["projects", "project"])?
        .into_iter()
        .map(|(start, end)| &output[start..end])
        .collect();
    let artifact = |xml: &str| -> Option<String> {
        xml_values(xml)
            .ok()?
            .get("project/artifactId")?
            .first()
            .cloned()
    };
    let ids: Vec<Option<String>> = reactor.iter().map(|xml| artifact(xml)).collect();
    let model = |module: &str| -> Result<String> {
        let declared = fs::read_to_string(workspace.join(module).join("pom.xml"))
            .ok()
            .and_then(|xml| artifact(&xml))
            .filter(|id| !id.contains('$'));
        let mut found = (0..reactor.len()).filter(|&i| declared.is_some() && ids[i] == declared);
        match (found.next(), found.next()) {
            (Some(i), None) => Ok(reactor[i].to_owned()),
            _ => effective_pom(workspace, module, false, executable, extra),
        }
    };
    let root_xml = if reactor.is_empty() {
        output.clone()
    } else {
        model(".")?
    };
    let root = xml_values(&root_xml)?;
    if root.contains_key("project/modules/module")
        && root
            .get("project/packaging")
            .and_then(|v| v.first())
            .map(String::as_str)
            != Some("pom")
    {
        return Err(
            "Automatic setup requires a pom-packaged Maven aggregator or a single JVM package"
                .into(),
        );
    }
    let mut pending = match root.get("project/modules/module") {
        Some(children) => children
            .iter()
            .map(|child| child_path(".", child))
            .collect::<Result<Vec<_>>>()?,
        None => vec![".".into()],
    };
    let mut models = BTreeMap::new();
    while let Some(module) = pending.pop() {
        let xml = if module == "." {
            root_xml.clone()
        } else {
            model(&module)?
        };
        let values = xml_values(&xml)?;
        // A nested aggregator builds nothing itself: its modules take its place.
        if let Some(children) = values
            .get("project/modules/module")
            .filter(|_| module != ".")
        {
            for child in children {
                pending.push(child_path(&module, child)?);
            }
            continue;
        }
        if models.insert(module.clone(), (xml, values)).is_some() {
            return Err(format!("Maven module {module} is listed twice").into());
        }
    }
    Ok(models)
}

/// The effective model of every Maven module, by module directory, for comparing builds.
/// `extra` keeps only the arguments that shape the model.
pub(crate) fn effective_models(
    workspace: &Path,
    executable: &str,
    extra: &[String],
) -> Result<Models> {
    maven_models(workspace, executable, &model_args("maven", extra))
}

/// An effective model split for comparing builds, with comments removed (Maven's help plugin
/// stamps its output with the date): `<dependencies>` and `<dependencyManagement>`, which
/// decide the class path; `<properties>` by name; and everything else.
#[derive(Debug, PartialEq)]
pub(crate) struct Sections {
    pub rest: String,
    pub dependencies: String,
    pub properties: BTreeMap<String, String>,
}

pub(crate) fn dependency_sections(xml: &str) -> Result<Sections> {
    let mut ranges = Vec::new();
    for section in ["dependencies", "dependencyManagement", "properties"] {
        ranges.extend(element_ranges(xml, &["project", section])?);
    }
    ranges.sort_unstable();
    let (mut rest, mut dependencies, mut properties, mut at) =
        (String::new(), String::new(), BTreeMap::new(), 0);
    for (start, end) in ranges {
        rest.push_str(&xml[at..start]);
        let section = &xml[start..end];
        if section.starts_with("<properties") {
            for (key, values) in xml_values(section)? {
                if let Some(name) = key.strip_prefix("properties/") {
                    properties.insert(name.to_owned(), values.join("\n"));
                }
            }
        } else {
            dependencies.push_str(section);
        }
        at = end;
    }
    rest.push_str(&xml[at..]);
    let uncommented = |text: &str| -> Result<String> {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("<!--") {
            out.push_str(&rest[..start]);
            let end = rest[start..].find("-->").ok_or("Unclosed XML comment")?;
            rest = &rest[start + end + 3..];
        }
        out.push_str(rest);
        Ok(out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n"))
    };
    Ok(Sections {
        rest: uncommented(&rest)?,
        dependencies: uncommented(&dependencies)?,
        properties,
    })
}

fn maven_graph(workspace: &Path, models: &Models) -> Result<Config> {
    let mut coordinates = BTreeMap::new();
    for (module, (_, values)) in models {
        if coordinates
            .insert(coordinate(values)?, module.clone())
            .is_some()
        {
            return Err("Duplicate Maven coordinates".into());
        }
    }
    let mut properties = BTreeMap::new();
    for module in models.keys() {
        if let Some(other) = properties.insert(skip_property(module), module) {
            return Err(format!(
                "Modules {other} and {module} would share the property {}",
                skip_property(module)
            )
            .into());
        }
    }
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut shared = BTreeSet::new();
    for (module, (xml, values)) in models {
        let mut dependencies = BTreeSet::new();
        for (start, end) in element_ranges(xml, &["project", "dependencies", "dependency"])? {
            let dependency = xml_values(&xml[start..end])?;
            let value = |key: &str| {
                dependency
                    .get(&format!("dependency/{key}"))
                    .and_then(|v| v.first())
                    .map(String::as_str)
            };
            let (Some(group), Some(artifact)) = (value("groupId"), value("artifactId")) else {
                return Err("Incomplete Maven dependency coordinates".into());
            };
            if let Some(sibling) = coordinates.get(&format!("{group}:{artifact}")) {
                dependencies.insert(sibling.clone());
                // A test-jar carries the sibling's test classes to this module.
                if value("type") == Some("test-jar") || value("classifier") == Some("tests") {
                    shared.insert(sibling.clone());
                }
            }
        }
        // Plugins, processors, unpacked artifacts, and directories may carry test code too.
        let uses = build_uses(values, &coordinates, workspace, module);
        shared.extend(uses.iter().filter(|used| *used != module).cloned());
        dependencies.extend(uses);
        dependencies.remove(module);
        graph.insert(module.clone(), dependencies.into_iter().collect());
    }
    Ok(serde_json::from_value(serde_json::json!({
        "tool": "maven", "modules": graph, "shared_tests": shared,
    }))?)
}

fn gradle_model(
    workspace: &Path,
    executable: &str,
    extra: &[String],
    build_logic: bool,
) -> Result<serde_json::Value> {
    let script = gradle_script()?;
    let output = tempfile::NamedTempFile::new()?;
    let status = Command::new(executable)
        .current_dir(workspace)
        // Discovery reads the project model at execution time.
        .args([
            "--console=plain",
            "--no-configuration-cache",
            "--init-script",
        ])
        .arg(script.path())
        .arg(format!("-Pimpact.output={}", output.path().display()))
        .arg(format!("-Pimpact.buildLogic={build_logic}"))
        .arg("impactInit")
        .args(extra)
        .stdout(std::io::stderr())
        .status()?;
    if !status.success() {
        return Err("Gradle module discovery failed".into());
    }
    Ok(serde_json::from_slice(&fs::read(output.path())?)?)
}

fn gradle_graph(workspace: &Path, executable: &str, extra: &[String]) -> Result<Config> {
    fn included(model: &mut serde_json::Value) -> Result<Vec<PathBuf>> {
        Ok(serde_json::from_value(
            model
                .as_object_mut()
                .ok_or("Invalid Gradle discovery result")?
                .remove("included_builds")
                .unwrap_or_else(|| serde_json::json!([])),
        )?)
    }
    let executable = if Path::new(executable).is_relative() && executable.contains('/') {
        workspace.join(executable).to_string_lossy().into_owned()
    } else {
        executable.to_owned()
    };
    let mut model = gradle_model(workspace, &executable, extra, false)?;
    let mut pending = included(&mut model)?;
    let mut config: Config = serde_json::from_value(model)?;
    let root = workspace.canonicalize()?;
    let mut visited = BTreeSet::new();
    while let Some(directory) = pending.pop() {
        let directory = directory.canonicalize()?;
        let relative = directory.strip_prefix(&root).map_err(|_| {
            format!(
                "Included plugin builds must be inside the workspace: {}",
                directory.display()
            )
        })?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        if relative.is_empty() || !crate::valid_module(&relative) {
            return Err(format!("Unsupported included build directory: {relative:?}").into());
        }
        if visited.insert(relative) {
            let mut model = gradle_model(&directory, &executable, extra, true)?;
            pending.extend(included(&mut model)?);
        }
    }
    config.build_logic = visited.into_iter().collect();
    Ok(config)
}

/// The module graph the build declares now.
fn graph(workspace: &Path, tool: &str, executable: &str, extra: &[String]) -> Result<Config> {
    if tool == "maven" {
        maven_graph(workspace, &maven_models(workspace, executable, extra)?)
    } else {
        gradle_graph(workspace, executable, extra)
    }
}

/// The build arguments that shape the project model: profiles, properties, settings, init
/// scripts, and offline mode. Goals, tasks, and their options would run work.
fn model_args(tool: &str, extra: &[String]) -> Vec<String> {
    let (valued, flags): (&[&str], &[&str]) = if tool == "gradle" {
        (
            &[
                "-P",
                "-D",
                "--project-prop",
                "--system-prop",
                "-I",
                "--init-script",
                "-g",
                "--gradle-user-home",
            ],
            &["--offline"],
        )
    } else {
        (
            &[
                "-P",
                "-D",
                "--activate-profiles",
                "--define",
                "-s",
                "--settings",
                "-gs",
                "--global-settings",
            ],
            &["-o", "--offline"],
        )
    };
    let mut kept = Vec::new();
    let mut args = extra.iter();
    while let Some(arg) = args.next() {
        if valued.contains(&arg.as_str()) {
            kept.push(arg.clone());
            kept.extend(args.next().cloned());
        } else if flags.contains(&arg.as_str())
            || (arg.len() > 2 && (arg.starts_with("-P") || arg.starts_with("-D")))
            || valued
                .iter()
                .any(|v| v.starts_with("--") && arg.starts_with(&format!("{v}=")))
        {
            kept.push(arg.clone());
        }
    }
    kept
}

/// Why `config` no longer describes the build's module graph, or `None` when it still declares
/// every module, dependency edge, and shared test module the build reports. Additional declared
/// edges are kept on purpose, as `refresh` keeps them.
pub fn stale(
    config: &Config,
    workspace: &Path,
    executable: &str,
    extra: &[String],
    current: Option<&Models>,
) -> Result<Option<String>> {
    let found = match current {
        Some(models) => maven_graph(workspace, models)?,
        None => graph(
            workspace,
            &config.tool,
            executable,
            &model_args(&config.tool, extra),
        )?,
    };
    if found.modules.keys().ne(config.modules.keys()) {
        return Ok(Some("modules were added or removed".into()));
    }
    if found.build_logic != config.build_logic {
        return Ok(Some("included plugin builds were added or removed".into()));
    }
    for (module, dependencies) in &found.modules {
        if let Some(dependency) = dependencies
            .iter()
            .find(|d| !config.modules[module].contains(d))
        {
            return Ok(Some(format!("{module} now depends on {dependency}")));
        }
    }
    Ok(match (&config.shared_tests, &found.shared_tests) {
        (Some(_), None) => Some("the build did not report shared test modules".into()),
        (Some(declared), Some(found)) => found
            .iter()
            .find(|module| !declared.contains(module))
            .map(|module| format!("other modules now use the tests of {module}")),
        (None, _) => None,
    })
}

pub fn init(args: Vec<String>, refresh: bool) -> Result<u8> {
    let mut workspace = PathBuf::from(".");
    let mut tool = None;
    let mut executable = None;
    let mut extra = Vec::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            extra.extend(args);
            break;
        }
        if matches!(arg.as_str(), "--help" | "-h") {
            println!(
                "sieve init|refresh [--workspace PATH] [--tool maven|gradle|jest|vitest] [--executable PATH] [-- BUILD_FLAGS]\n\
                Discovers JVM modules or Jest/Vitest source roots, writes impact.json, and installs Maven test plugin properties.\n\
                init refuses existing configuration; refresh rediscovers the graph and preserves additional declared edges."
            );
            return Ok(0);
        }
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {arg}"))?;
        match arg.as_str() {
            "--workspace" => workspace = value.into(),
            "--tool" => tool = Some(value),
            "--executable" => executable = Some(value),
            _ => return Err(format!("Unknown option: {arg}").into()),
        }
    }
    let workspace = workspace.canonicalize()?;
    let config_path = workspace.join("impact.json");
    if !refresh && fs::symlink_metadata(&config_path).is_ok() {
        return Err("impact.json already exists; setup refuses to overwrite it".into());
    }
    let previous: Option<Config> = if refresh {
        Some(serde_json::from_slice(&fs::read(&config_path)?)?)
    } else {
        None
    };
    if tool.is_none() {
        tool = previous.as_ref().map(|c| c.tool.clone());
    }
    let tool =
        match tool {
            Some(tool) if matches!(tool.as_str(), "maven" | "gradle" | "jest" | "vitest") => tool,
            Some(_) => return Err("--tool must be maven, gradle, jest, or vitest".into()),
            None => match (
                workspace.join("pom.xml").is_file(),
                [
                    "build.gradle",
                    "build.gradle.kts",
                    "settings.gradle",
                    "settings.gradle.kts",
                ]
                .iter()
                .any(|f| workspace.join(f).is_file()),
            ) {
                (true, false) => "maven".into(),
                (false, true) => "gradle".into(),
                (false, false) if crate::js::detect(&workspace).is_some() => {
                    crate::js::detect(&workspace).unwrap()?
                }
                _ => return Err(
                    "Cannot unambiguously detect the build tool; specify --tool maven or gradle"
                        .into(),
                ),
            },
        };
    if crate::js::is_js(&tool) {
        if previous.as_ref().is_some_and(|p| p.tool != tool) {
            return Err("refresh cannot change the build tool".into());
        }
        let config = crate::js::configure(&workspace, &tool, executable, &extra, previous)?;
        config.validate(&workspace)?;
        fs::write(config_path, serde_json::to_string_pretty(&config)? + "\n")?;
        println!("Configured {tool} test selection in {} with source roots {}. Review and commit impact.json.\nRun: sieve run --workspace {} --base origin/main", workspace.display(), config.sources.join(", "), workspace.display());
        return Ok(0);
    }
    let executable = executable.unwrap_or_else(|| default_executable(&workspace, &tool));
    // The embedded extension skips upstream modules' tests, so POMs stay as they are. Without
    // it, every module gets the adapter; with it, `refresh` keeps adapters already installed.
    let adapter = tool == "maven" && maven_adapter_needed(&workspace);
    if adapter {
        check_execution_skips(&fs::read_to_string(workspace.join("pom.xml"))?)?;
    }
    let mut config = graph(&workspace, &tool, &executable, &extra)?;
    let mut edits = Vec::new();
    if tool == "maven" {
        for module in config.modules.keys() {
            let pom = workspace.join(module).join("pom.xml");
            let xml = fs::read_to_string(&pom)?;
            let installed = xml.contains(&format!("<{}>", skip_property(module)));
            if adapter || (refresh && installed) {
                edits.push((pom, install_maven_adapter(&xml, module, refresh)?));
            }
        }
    }
    if let Some(previous) = previous {
        if previous.tool != config.tool {
            return Err("refresh cannot change the build tool".into());
        }
        config.ignore = previous.ignore;
        config.class_level = previous.class_level;
        config.explicit_construction = previous.explicit_construction;
        config.must_run = previous.must_run;
        config.generated = previous.generated;
        config.records = previous.records;
        config.record_env = previous.record_env;
        config.record_ignore_properties = previous.record_ignore_properties;
        config.with = previous.with;
        let known: std::collections::BTreeSet<_> = config.modules.keys().cloned().collect();
        for (module, dependencies) in &mut config.modules {
            dependencies.extend(
                previous
                    .modules
                    .get(module)
                    .into_iter()
                    .flatten()
                    .filter(|d| known.contains(*d))
                    .cloned(),
            );
            dependencies.sort();
            dependencies.dedup();
        }
        // Shared test modules declared by hand survive, like additional edges.
        if let (Some(shared), Some(declared)) = (&mut config.shared_tests, previous.shared_tests) {
            shared.extend(declared.into_iter().filter(|m| known.contains(m)));
            shared.sort();
            shared.dedup();
        }
    }
    // Build discovery and every planned POM edit must succeed before changing project files.
    config.validate(&workspace)?;
    // The fingerprint covers the edited POMs, so it follows the edits; a failure restores
    // them, so a later `init` does not find a half-installed adapter.
    let mut originals = Vec::new();
    let written = (|| -> Result<()> {
        for (path, text) in &edits {
            originals.push((path.clone(), fs::read(path)?));
            fs::write(path, text)?;
        }
        config.build_fingerprint = Some(crate::fingerprint::build_inputs_with_logic(
            &workspace,
            &config.build_logic,
        )?);
        fs::write(&config_path, serde_json::to_string_pretty(&config)? + "\n")?;
        Ok(())
    })();
    if let Err(error) = written {
        for (path, bytes) in originals {
            let _ = fs::write(path, bytes);
        }
        return Err(error);
    }
    let local = config.records == Some(true);
    let mode = if local {
        "local records (developer machines only)"
    } else if config.class_level {
        "class-level"
    } else {
        "module-level"
    };
    println!(
        "Configured {tool} test selection in {}.\nMode: {mode}; modules: {}. Review impact.json and any POM changes.",
        workspace.display(),
        config.modules.len()
    );
    if local {
        println!("Keep records disabled in consumer CI; prefer explicit sieve run --records for developer runs.");
    } else {
        println!("Commit the reviewed configuration and POM changes.");
        if config.modules.len() == 1 {
            if !config.class_level {
                println!("Single module: source changes still run its full suite. Evaluate \"class_level\": true in impact.json to narrow test classes.");
            }
            if config.modules.contains_key(".") {
                println!("Developer trial: sieve run --records (Java 17+ test JVM; first run records every test).");
            }
        }
    }
    let lifecycle = match (tool.as_str(), local) {
        ("maven", false) => "clean verify",
        ("gradle", false) => "clean check",
        ("maven", true) => "verify (incremental; cleans when needed)",
        _ => "Test tasks (incremental; other check tasks need an explicit check argument)",
    };
    println!("Build: {lifecycle}. Review custom tasks, coverage and packaging; partial selection limits build outputs.");
    let evaluation = if local { "--walk" } else { "--run" };
    println!("From this workspace, evaluate: sieve replay --workspace . --commits 20 {evaluation}\nAppend the same build flags used by the reference build after --. Compare wall time and missed failures; keep existing full-suite checks.");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maven_adapter_preserves_profiles_and_existing_configuration() -> Result<()> {
        for xml in [
            "<project><artifactId>x</artifactId></project>",
            "<project><profiles/></project>",
            "<project><profiles><profile><id>existing</id></profile></profiles></project>",
        ] {
            let result = install_maven_adapter(xml, "pricing", false)?;
            let values = xml_values(&result)?;
            assert_eq!(
                values["project/properties/impact.skip.pricing"],
                ["${skipTests}"]
            );
            assert_eq!(
                values["project/build/plugins/plugin/configuration/skipTests"],
                ["${impact.skip.pricing}", "${impact.skip.pricing}"]
            );
            assert!(install_maven_adapter(&result, "pricing", false).is_err());
            assert_eq!(install_maven_adapter(&result, "pricing", true)?, result);
            if xml.contains("existing") {
                assert!(result.contains("<id>existing</id>"));
            }
        }
        let legacy = "<project><profiles><profile><id>java-test-impact</id><activation><property><name>impact.skip.pricing</name><value>true</value></property></activation><properties><maven.test.skip>true</maven.test.skip></properties></profile></profiles></project>";
        assert!(install_maven_adapter(legacy, "pricing", false).is_err());
        let migrated = install_maven_adapter(legacy, "pricing", true)?;
        assert!(!migrated.contains("<maven.test.skip>"));
        assert!(!migrated.contains("java-test-impact"));
        assert!(install_maven_adapter(
            &legacy.replace("impact.skip.pricing", "custom"),
            "pricing",
            true
        )
        .is_err());
        assert!(install_maven_adapter("<project><build><plugins><plugin><artifactId>maven-surefire-plugin</artifactId><executions><execution><configuration><skipTests>false</skipTests></configuration></execution></executions></plugin></plugins></build></project>", ".", false).is_err());
        assert!(install_maven_adapter("<project>", ".", false).is_err());
        // Other plugins' execution-specific `skip` settings never skip tests.
        let exec = "<project><build><plugins><plugin><artifactId>exec-maven-plugin</artifactId><executions><execution><configuration><skip>true</skip></configuration></execution></executions></plugin></plugins></build></project>";
        assert!(install_maven_adapter(exec, ".", false)?.contains("<skip>true</skip>"));
        // A project's own skip setting is never silently replaced.
        for value in ["true", "${skipUnitTests}"] {
            let own = format!("<project><build><plugins><plugin><artifactId>maven-surefire-plugin</artifactId><configuration><skipTests>{value}</skipTests></configuration></plugin></plugins></build></project>");
            assert!(install_maven_adapter(&own, ".", false).is_err(), "{value}");
        }
        // Earlier installs, whose property was `false`, migrate on refresh.
        let old = install_maven_adapter("<project/>", "core", false)?
            .replace(">${skipTests}<", ">false<");
        let migrated = xml_values(&install_maven_adapter(&old, "core", true)?)?;
        assert_eq!(
            migrated["project/properties/impact.skip.core"],
            ["${skipTests}"]
        );
        Ok(())
    }

    #[test]
    fn discovery_keeps_only_the_arguments_that_shape_the_model() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let maven = args(&[
            "-Pci",
            "-T",
            "4",
            "jacoco:report",
            "-s",
            "settings.xml",
            "-D",
            "a=b",
            "-Dx=y",
            "--offline",
            "-pl",
            "core",
            "--settings=other.xml",
        ]);
        assert_eq!(
            model_args("maven", &maven),
            args(&[
                "-Pci",
                "-s",
                "settings.xml",
                "-D",
                "a=b",
                "-Dx=y",
                "--offline",
                "--settings=other.xml"
            ])
        );
        let gradle = args(&[
            "test",
            "--tests",
            "Foo",
            "-Pci",
            "-x",
            "lint",
            "--offline",
            "-I",
            "init.gradle",
            "--init-script=more.gradle",
            "--continue",
        ]);
        assert_eq!(
            model_args("gradle", &gradle),
            args(&[
                "-Pci",
                "--offline",
                "-I",
                "init.gradle",
                "--init-script=more.gradle"
            ])
        );
    }

    #[test]
    fn nested_modules_get_distinct_skip_properties() {
        assert_eq!(skip_property("."), "impact.skip.root");
        assert_eq!(
            skip_property("services/orders"),
            "impact.skip.services.orders"
        );
        assert_eq!(
            child_path("services", "./orders/").unwrap(),
            "services/orders"
        );
        for bad in ["../escape", "orders/pom-alt.xml", "", "/abs"] {
            assert!(child_path(".", bad).is_err(), "{bad}");
        }
    }
}
