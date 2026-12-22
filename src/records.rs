//! Local mode (ADR 0001, ADR 0002): the agent runs inside the test JVM, asks `sieve decide`
//! which test classes to drop at discovery, and hands what each class executed to
//! `sieve record`. A test class is dropped when its last run passed and nothing it executed
//! or read has changed since, or, without a record, when static analysis shows it reaches no
//! change since a green `--base`.
use crate::{bytecode, classes, fingerprint, settings, Config, Result, Selection};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::Write,
    path::{Component, Path, PathBuf},
    process::Command,
    time::{Duration, Instant, SystemTime},
};

const DIR: &str = ".sieve";

/// Jupiter method name to project method hits. The empty key is shared setup or teardown.
type Cases = BTreeMap<String, BTreeSet<String>>;

/// Store-wide scans need only the external inputs, not every test method's hits.
#[derive(Deserialize)]
struct RecordInputs {
    #[serde(default)]
    passed: bool,
    snapshot: String,
    #[serde(default)]
    classpath: String,
    files: BTreeMap<String, String>,
}

/// What one test class did across its passing runs since the class itself last changed.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// Digest of the test class and its nested classes.
    test: String,
    passed: bool,
    jdk: String,
    /// Invocation, test-JVM properties and declared environment inputs.
    #[serde(default)]
    context: String,
    /// Ran against a Spring test context, whose startup work is included.
    #[serde(default)]
    spring: bool,
    build: String,
    /// The set of resource files on the test classpath.
    resources: String,
    /// Class shapes when the record was last extended.
    snapshot: String,
    /// `owner#name(descriptor)` to body hash.
    methods: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cases: Cases,
    /// Workspace-relative path to content hash; `-` for a file that did not exist.
    files: BTreeMap<String, String>,
    /// Digest of the test class path's jars when the record was last extended.
    #[serde(default)]
    classpath: String,
    /// Content hash to slot of each class-path jar whose code ran or whose entries were read.
    #[serde(default)]
    jars: BTreeMap<String, String>,
}

/// What a class looked like when a record was last extended. Fields missing from older
/// snapshots compare as changed.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Shape {
    shape: String,
    wiring: String,
    supers: Vec<String>,
    component: bool,
    #[serde(default)]
    api: String,
    #[serde(default)]
    structure: String,
    #[serde(default)]
    declared: String,
    #[serde(default)]
    injection: String,
    #[serde(default)]
    wired: BTreeMap<String, bytecode::Wired>,
    #[serde(default)]
    plain: BTreeSet<String>,
    #[serde(default)]
    routes: BTreeMap<String, Vec<String>>,
    /// Compiled from test sources.
    #[serde(default)]
    test: bool,
}

type Snapshot = BTreeMap<String, Shape>;

#[derive(Deserialize)]
struct Raw {
    jdk: String,
    #[serde(default)]
    session: String,
    /// When the test JVM started, in epoch milliseconds.
    #[serde(default)]
    started: u64,
    /// False when the run only selected: what ran and failed is known, not what it used.
    #[serde(default = "yes")]
    evidence: bool,
    parallel: bool,
    /// Agents that tell the evidence of overlapping test classes apart, or share it.
    #[serde(default)]
    parallel_safe: bool,
    #[serde(default)]
    selection_note: String,
    errors: Vec<String>,
    dropped: Vec<String>,
    #[serde(default)]
    dropped_methods: BTreeSet<String>,
    /// Jars of the test class path outside the workspace.
    #[serde(default)]
    classpath: Vec<String>,
    /// Jars of the test class path that the build packaged inside the workspace.
    #[serde(default)]
    packaged: Vec<String>,
    tests: Vec<RawTest>,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct RawTest {
    name: String,
    passed: bool,
    spring: bool,
    methods: Vec<String>,
    #[serde(default)]
    cases: Cases,
    files: Vec<String>,
}

/// What ran in one test JVM, for `sieve run --output`.
#[derive(Default, Serialize, Deserialize)]
struct Summary {
    ran: BTreeSet<String>,
    dropped: BTreeSet<String>,
    #[serde(default)]
    dropped_methods: BTreeSet<String>,
    notes: Vec<String>,
    #[serde(default)]
    reliable: bool,
}

fn prepare(workspace: &Path) -> Result<PathBuf> {
    let dir = workspace.join(DIR);
    for sub in ["records", "snapshots", "settings", "classpaths", "run"] {
        fs::create_dir_all(dir.join(sub))?;
    }
    let ignore = dir.join(".gitignore");
    if !ignore.is_file() {
        fs::write(ignore, "*\n")?;
    }
    Ok(dir)
}

fn options(args: Vec<String>, names: &[&str]) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if !names.contains(&arg.as_str()) {
            return Err(format!("Unknown option: {arg}").into());
        }
        let value = args
            .next()
            .ok_or_else(|| format!("Missing value for {arg}"))?;
        out.insert(arg, value);
    }
    Ok(out)
}

fn workspace_option(options: &BTreeMap<String, String>) -> Result<PathBuf> {
    Ok(PathBuf::from(
        options
            .get("--workspace")
            .ok_or("--workspace is required")?,
    )
    .canonicalize()?)
}

/// Native locks are released on process exit, including crashes.
struct Lock(fs::File);

impl Lock {
    fn open(dir: &Path, name: &str) -> Result<Self> {
        Ok(Self(
            fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(dir.join(name))?,
        ))
    }

    fn acquire(dir: &Path, name: &str) -> Result<Self> {
        let lock = Self::open(dir, name)?;
        let start = Instant::now();
        loop {
            match lock.0.try_lock() {
                Ok(()) => return Ok(lock),
                Err(fs::TryLockError::WouldBlock) => {
                    if start.elapsed() > Duration::from_secs(600) {
                        return Err(
                            format!("Timed out waiting for {}", dir.join(name).display()).into(),
                        );
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(fs::TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Wrapper forks share its session. An unrelated `sieve env` invocation fails open while
/// that wrapper owns the workspace; it must neither select nor write its shared run state.
fn execution_guard(dir: &Path, session: &str) -> Result<Option<Lock>> {
    let lock = Lock::open(dir, "execution.lock")?;
    match lock.0.try_lock() {
        Ok(()) if session.is_empty() => Ok(Some(lock)),
        Ok(()) => Err("The managed test JVM outlived its Sieve run; no records kept".into()),
        Err(fs::TryLockError::WouldBlock)
            if !session.is_empty() && fs::read_to_string(dir.join("session"))? == session =>
        {
            Ok(None)
        }
        Err(fs::TryLockError::WouldBlock) => {
            Err("Another Sieve run owns this workspace; running without record selection".into())
        }
        Err(fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

fn run_dir(dir: &Path, session: &str) -> PathBuf {
    dir.join(if session.is_empty() { "env-run" } else { "run" })
}

/// The modules of a workspace and where the build puts their output: from `impact.json`, or a
/// single Maven module for the configuration-free default.
struct Layout {
    workspace: PathBuf,
    config: Config,
}

impl Layout {
    fn read(workspace: &Path) -> Result<Self> {
        let path = workspace.join("impact.json");
        let config = match path.is_file() {
            true => Config::read(workspace)?,
            false => serde_json::from_value(serde_json::json!({
                "tool": "maven", "modules": {".": []},
            }))?,
        };
        Ok(Self {
            workspace: workspace.to_owned(),
            config,
        })
    }

    fn dir(&self, module: &str) -> PathBuf {
        match module {
            "." => self.workspace.clone(),
            module => self.workspace.join(module),
        }
    }

    /// Compiled classes and resources of every module, each marked `true` when it holds test
    /// output.
    fn outputs(&self) -> Vec<(PathBuf, bool)> {
        self.config
            .modules
            .keys()
            .flat_map(|module| self.module_outputs(module))
            .collect()
    }

    /// Gradle keeps one directory per language and source set; sets named like `test` or
    /// `integTest` hold tests.
    fn module_outputs(&self, module: &str) -> Vec<(PathBuf, bool)> {
        let dir = self.dir(module);
        if self.config.tool != "gradle" {
            let target = dir.join("target");
            return vec![
                (target.join("classes"), false),
                (target.join("test-classes"), true),
            ];
        }
        let build = dir.join("build");
        // The agent receives these before the first compilation, so conventional ones always
        // count.
        let mut dirs: Vec<PathBuf> = ["java", "kotlin", "groovy", "scala"]
            .iter()
            .flat_map(|l| ["main", "test"].map(|s| build.join("classes").join(l).join(s)))
            .chain(["main", "test"].map(|s| build.join("resources").join(s)))
            .collect();
        let languages = fs::read_dir(build.join("classes"))
            .into_iter()
            .flatten()
            .flatten();
        for language in languages.map(|e| e.path()) {
            for set in fs::read_dir(&language).into_iter().flatten().flatten() {
                dirs.push(set.path());
            }
        }
        for set in fs::read_dir(build.join("resources"))
            .into_iter()
            .flatten()
            .flatten()
        {
            dirs.push(set.path());
        }
        dirs.sort();
        dirs.dedup();
        dirs.into_iter()
            .map(|dir| {
                let set = dir.file_name().map(|n| n.to_string_lossy().to_lowercase());
                let test = set.is_some_and(|s| s.contains("test"));
                (dir, test)
            })
            .collect()
    }

    /// The modules `module` depends on, directly or not.
    fn dependencies(&self, module: &str) -> BTreeSet<&str> {
        let mut out = BTreeSet::new();
        let mut stack = vec![module];
        while let Some(at) = stack.pop() {
            for next in self.config.modules.get(at).into_iter().flatten() {
                if next != module && out.insert(next.as_str()) {
                    stack.push(next);
                }
            }
        }
        out
    }

    /// The output directories a test JVM of `module` may load classes from.
    fn visible(&self, module: &str) -> Vec<(PathBuf, bool, bool)> {
        let own = self.module_outputs(module).into_iter();
        let mut out: Vec<_> = own.map(|(dir, test)| (dir, test, true)).collect();
        for dependency in self.dependencies(module) {
            let shares = self.config.shares_tests(dependency);
            out.extend(
                self.module_outputs(dependency)
                    .into_iter()
                    .filter(|(dir, test)| !test || shares || dir.ends_with("testFixtures"))
                    .map(|(dir, test)| (dir, test, false)),
            );
        }
        out
    }

    /// The module whose tests the JVM runs, from the directory its build tool names.
    fn module(&self, dir: Option<&str>) -> Result<String> {
        if self.config.modules.keys().eq(["."]) {
            return Ok(".".into());
        }
        let dir = dir.ok_or("The test JVM does not name its module directory")?;
        let dir = Path::new(dir).canonicalize()?;
        self.config
            .modules
            .keys()
            .find(|m| self.dir(m).canonicalize().is_ok_and(|d| d == dir))
            .cloned()
            .ok_or_else(|| format!("{} is no module of impact.json", dir.display()).into())
    }
}

/// How selections name a test class: with its module, except in the workspace's root.
fn qualified(module: &str, test: &str) -> String {
    match module {
        "." => test.to_owned(),
        module => format!("{module}:{test}"),
    }
}

/// The [`qualified`] name of the top-level class in a report's `module:suite:class`. Without
/// other modules, reports of nested builds count for the workspace itself.
fn reported_class(config: &Config, id: &str) -> String {
    let (prefix, class) = id.rsplit_once(':').unwrap_or((".", id));
    let class = class.split('$').next().unwrap_or(class);
    let module = prefix.rsplit_once(':').map_or(prefix, |(module, _)| module);
    match config.modules.keys().eq(["."]) {
        true => class.to_owned(),
        false => qualified(module, class),
    }
}

/// Marks directories whose listing a test read, as the agent reports them.
const LISTED: &str = "ls:";

/// The state of a recorded path: the content hash of a file, `dir` for a directory, or `-`
/// when it does not exist. Spring Boot's build information is hashed without its timestamp,
/// which every native build rewrites.
fn file_hash(path: &Path) -> String {
    if path.is_dir() {
        return "dir".into();
    }
    file_state(path)
}

/// The state of a recorded key: for a listed directory (`ls:` prefix), its listing.
fn recorded_hash(workspace: &Path, key: &str) -> String {
    if let Some(dir) = key.strip_prefix(LISTED) {
        return listing_hash(&workspace.join(dir));
    }
    match key.strip_prefix(JAR) {
        Some(jar) => packaged_hash(workspace, &workspace.join(jar)),
        None => file_hash(&workspace.join(key)),
    }
}

/// The state of a jar the build packaged: its entries, without the project classes that the
/// method probes cover and the files that every build stamps anew.
fn packaged_hash(workspace: &Path, jar: &Path) -> String {
    let Ok(bytes) = fs::read(jar) else {
        return "-".into();
    };
    let (Some(entries), Ok(layout)) = (jar_entries(&bytes), Layout::read(workspace)) else {
        return bytecode::hash(&bytes);
    };
    let outputs = layout.outputs();
    let mut kept: Vec<String> = entries
        .into_iter()
        .filter(|(name, _)| {
            let stamped = name == "META-INF/build-info.properties"
                || name.starts_with("META-INF/maven/") && name.ends_with("/pom.properties");
            let probed = name.ends_with(".class")
                && !name.starts_with("META-INF/")
                && outputs.iter().any(|(dir, _)| dir.join(name).is_file());
            !stamped && !probed
        })
        .map(|(name, crc)| format!("{crc:08x} {name}"))
        .collect();
    kept.sort();
    bytecode::hash(kept.join("\n").as_bytes())
}

/// Name and CRC-32 of each entry in a zip file's central directory, or `None` when it has a
/// form this does not read, such as Zip64.
fn jar_entries(bytes: &[u8]) -> Option<Vec<(String, u32)>> {
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let end = (0..=bytes.len().checked_sub(22)?)
        .rev()
        .take(1 << 16)
        .find(|&at| bytes[at..].starts_with(b"PK\x05\x06"))?;
    let count = u16_at(end + 10)?;
    let size = u32_at(end + 12)?;
    if count == u16::MAX || size == u32::MAX {
        return None;
    }
    // Relative to the end record: a launch script in front of the archive shifts the offset.
    let mut at = end.checked_sub(size as usize)?;
    let mut entries = Vec::new();
    for _ in 0..count {
        if !bytes.get(at..)?.starts_with(b"PK\x01\x02") {
            return None;
        }
        let name = u16_at(at + 28)? as usize;
        let rest = u16_at(at + 30)? as usize + u16_at(at + 32)? as usize;
        let text = String::from_utf8_lossy(bytes.get(at + 46..at + 46 + name)?);
        entries.push((text.into_owned(), u32_at(at + 16)?));
        at += 46 + name + rest;
    }
    (at == end).then_some(entries)
}

/// [`recorded_hash`] of each file once per command: overlapping test classes all list the
/// same files. Only for commands that run while the workspace holds still.
struct Hashes<'a> {
    workspace: &'a Path,
    known: std::cell::RefCell<BTreeMap<String, String>>,
}

impl<'a> Hashes<'a> {
    fn new(workspace: &'a Path) -> Self {
        Self {
            workspace,
            known: Default::default(),
        }
    }

    fn of(&self, key: &str) -> String {
        if let Some(hash) = self.known.borrow().get(key) {
            return hash.clone();
        }
        let hash = recorded_hash(self.workspace, key);
        self.known.borrow_mut().insert(key.into(), hash.clone());
        hash
    }
}

fn listing_hash(path: &Path) -> String {
    if path.is_dir() {
        // A listing counts; class files are left out, because component scanning is covered
        // by the Spring wiring rule and class changes by the method and shape rules.
        return format!(
            "dir:{}",
            bytecode::hash(listing(path).join("\n").as_bytes())
        );
    }
    file_state(path)
}

fn file_state(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return "-".into();
    };
    if path.ends_with("META-INF/build-info.properties") {
        let text = String::from_utf8_lossy(&bytes);
        let kept: Vec<&str> = text
            .lines()
            .filter(|l| !l.starts_with("build.time="))
            .collect();
        return bytecode::hash(kept.join("\n").as_bytes());
    }
    bytecode::hash(&bytes)
}

/// The build output as it is now, as the test JVMs of one module see it.
struct Current {
    digests: BTreeMap<String, bytecode::Digest>,
    classes: Vec<classes::Class>,
    /// Whether each class is the module's own, rather than one of its dependencies'.
    own: Vec<bool>,
    index: BTreeMap<String, usize>,
    component: Vec<bool>,
    context: Vec<bool>,
    build: String,
    resources: String,
    /// Modification time of the newest class file.
    newest: SystemTime,
    /// Classes with TestNG methods that prepare or create other classes' tests.
    suite_wide: BTreeSet<String>,
    /// Some TestNG test needs the tests of a group, which any class may hold.
    grouped: bool,
}

/// TestNG annotations whose methods reach beyond the class declaring them.
const SUITE_WIDE: &[&str] = &[
    "BeforeSuite",
    "AfterSuite",
    "BeforeTest",
    "AfterTest",
    "BeforeGroups",
    "AfterGroups",
    "Factory",
];

/// Whether a class file's constant pool holds `text`.
fn mentions(bytes: &[u8], text: &str) -> bool {
    bytes.windows(text.len()).any(|w| w == text.as_bytes())
}

/// Build inputs: the workspace's, and the parent POMs it inherits from outside it.
fn build_inputs(workspace: &Path) -> Result<String> {
    let mut h = bytecode::Hasher::default();
    let config = read_json::<Config>(&workspace.join("impact.json"));
    let build_logic = config
        .as_ref()
        .map_or(&[][..], |c| c.build_logic.as_slice());
    h.field(fingerprint::build_inputs_with_logic(workspace, build_logic)?.as_bytes());
    let mut pom = workspace.join("pom.xml");
    for _ in 0..8 {
        let Ok(xml) = fs::read_to_string(&pom) else {
            break;
        };
        let Some(parent) = xml
            .split_once("<parent>")
            .and_then(|(_, rest)| rest.split_once("</parent>"))
        else {
            break;
        };
        let relative = match parent.0.split_once("<relativePath>") {
            Some((_, rest)) => rest
                .split_once("</relativePath>")
                .map_or("", |(p, _)| p.trim()),
            None if parent.0.contains("<relativePath/>")
                || parent.0.contains("<relativePath />") =>
            {
                ""
            }
            None => "../pom.xml",
        };
        if relative.is_empty() {
            break;
        }
        let dir = pom.parent().ok_or("No parent directory")?;
        let mut next = dir.join(relative);
        if next.is_dir() {
            next = next.join("pom.xml");
        }
        let Ok(bytes) = fs::read(&next) else {
            break;
        };
        if next.starts_with(workspace) {
            break;
        }
        h.field(next.to_string_lossy().as_bytes()).field(&bytes);
        pom = next;
    }
    Ok(h.finish())
}

impl Current {
    fn load(layout: &Layout, module: &str) -> Result<Self> {
        fn walk(
            root: &Path,
            dir: &Path,
            (test, own): (bool, bool),
            current: &mut Current,
            resources: &mut Vec<String>,
        ) -> Result<()> {
            for entry in fs::read_dir(dir)? {
                let path = entry?.path();
                if path.is_dir() {
                    walk(root, &path, (test, own), current, resources)?;
                } else if path.extension().is_some_and(|e| e == "class") {
                    let bytes = fs::read(&path)?;
                    if let Ok(modified) = fs::metadata(&path).and_then(|m| m.modified()) {
                        current.newest = current.newest.max(modified);
                    }
                    let error = |e| format!("{}: {e}", path.display());
                    let mut class = classes::parse(&bytes).map_err(error)?;
                    let digest = bytecode::digest(&bytes).map_err(error)?;
                    if class.name == "module-info" {
                        continue;
                    }
                    class.test = test;
                    if let Some(&known) = current.index.get(&class.name).filter(|_| !own) {
                        // The module's own class comes first on the class path. Between two
                        // dependencies the order is unknown here.
                        if current.own[known]
                            || current.digests.get(&class.name) == Some(&digest)
                            || class.name.ends_with("package-info")
                        {
                            continue;
                        }
                        return Err(format!(
                            "{} is in several modules; see {}",
                            class.name,
                            path.display()
                        )
                        .into());
                    }
                    current.own.push(own);
                    if mentions(&bytes, "Lorg/testng/annotations/") {
                        current.grouped |= mentions(&bytes, "dependsOnGroups");
                        if SUITE_WIDE
                            .iter()
                            .any(|a| mentions(&bytes, &format!("Lorg/testng/annotations/{a};")))
                        {
                            current.suite_wide.insert(class.name.clone());
                        }
                    }
                    current
                        .index
                        .insert(class.name.clone(), current.classes.len());
                    current.digests.insert(digest.name.clone(), digest);
                    current.classes.push(class);
                } else {
                    let relative = path
                        .strip_prefix(root)?
                        .to_string_lossy()
                        .replace('\\', "/");
                    resources.push(relative);
                }
            }
            Ok(())
        }
        let workspace = &layout.workspace;
        let mut current = Current {
            digests: BTreeMap::new(),
            classes: Vec::new(),
            own: Vec::new(),
            index: BTreeMap::new(),
            component: Vec::new(),
            context: Vec::new(),
            build: build_inputs(workspace)?,
            resources: String::new(),
            newest: SystemTime::UNIX_EPOCH,
            suite_wide: BTreeSet::new(),
            grouped: false,
        };
        let mut resources = Vec::new();
        for (dir, test, own) in layout.visible(module) {
            if dir.is_dir() {
                walk(workspace, &dir, (test, own), &mut current, &mut resources)?;
            }
        }
        resources.sort();
        current.resources = bytecode::hash(resources.join("\n").as_bytes());
        (current.component, current.context) = classes::kinds(&current.classes);
        Ok(current)
    }

    fn snapshot(&self) -> Snapshot {
        self.digests
            .iter()
            .map(|(name, d)| {
                // A test class that starts a context is not one of its components.
                let index = self.index.get(name).copied();
                let component = index.is_some_and(|i| self.component[i] && !self.context[i]);
                let shape = Shape {
                    shape: d.shape.clone(),
                    wiring: d.wiring.clone(),
                    supers: d.supers.clone(),
                    component,
                    api: d.api.clone(),
                    structure: d.structure.clone(),
                    declared: d.declared.clone(),
                    injection: d.injection.clone(),
                    wired: d.wired.clone(),
                    plain: d.plain.clone(),
                    routes: d.routes.clone(),
                    test: index.is_some_and(|i| self.classes[i].test),
                };
                (name.clone(), shape)
            })
            .collect()
    }

    /// Digest of a top-level test class (binary name) and its nested classes.
    fn test_hash(&self, test: &str) -> String {
        let internal = test.replace('.', "/");
        let nested = format!("{internal}$");
        let mut h = bytecode::Hasher::default();
        for (name, d) in &self.digests {
            if *name == internal || name.starts_with(&nested) {
                h.field(name.as_bytes()).field(d.shape.as_bytes());
                for (method, hash) in &d.methods {
                    h.field(method.as_bytes()).field(hash.as_bytes());
                }
            }
        }
        h.finish()
    }

    fn method(&self, key: &str) -> Option<&String> {
        let (owner, method) = key.split_once('#')?;
        self.digests.get(owner)?.methods.get(method)
    }

    /// Binary names of the module's top-level test classes.
    fn tests(&self) -> BTreeSet<String> {
        self.classes
            .iter()
            .zip(&self.own)
            .filter(|(_, own)| **own)
            .map(|(c, _)| c)
            .filter(|c| c.test && !c.annotation && !c.abstract_ && !c.name.contains('$'))
            .map(|c| c.name.replace('/', "."))
            .collect()
    }

    /// Whether dropping a TestNG class could change what the others see or run.
    fn shapes_suite(&self, test: &str) -> bool {
        let mut pending = vec![test.replace('.', "/")];
        while let Some(name) = pending.pop() {
            if self.grouped || self.suite_wide.contains(&name) {
                return true;
            }
            pending.extend(self.class(&name).into_iter().flat_map(|c| c.supers.clone()));
        }
        false
    }

    fn context_test(&self, test: &str) -> bool {
        self.index
            .get(&test.replace('.', "/"))
            .is_some_and(|&i| self.context[i])
    }

    /// Require the entire declared inventory, not just the leaves a launcher happened to run.
    fn case_inventory(&self, test: &str) -> Option<BTreeSet<String>> {
        let owner = test.replace('.', "/");
        let class = self.class(&owner)?;
        if self.context_test(test)
            || class.supers.iter().any(|s| s != "java/lang/Object")
            || class
                .annotations
                .iter()
                .any(|a| a.name != "kotlin/Metadata")
            || test.contains(['#', '\r', '\n'])
        {
            return None;
        }
        let mut cases = BTreeSet::new();
        for (key, member) in &self.digests.get(&owner)?.wired {
            for annotation in &member.annotations {
                match annotation.as_str() {
                    "org/junit/jupiter/api/Test" => {
                        let name = key.strip_suffix("()V")?;
                        if name.is_empty() || name.contains(['#', '\r', '\n']) {
                            return None;
                        }
                        cases.insert(name.to_owned());
                    }
                    "org/junit/jupiter/api/BeforeEach"
                    | "org/junit/jupiter/api/AfterEach"
                    | "org/junit/jupiter/api/DisplayName"
                    | "org/jetbrains/annotations/NotNull"
                    | "org/jetbrains/annotations/Nullable" => {}
                    _ => return None,
                }
            }
        }
        (cases.len() > 1).then_some(cases)
    }

    fn case_evidence(
        &self,
        test: &str,
        mut cases: Cases,
        old: Option<&Record>,
        omitted: &BTreeSet<&str>,
    ) -> Option<Cases> {
        cases.get("")?;
        let expected = self.case_inventory(test)?;
        let owner = test.replace('.', "/");
        for name in &expected {
            if omitted.contains(name.as_str()) {
                if cases.contains_key(name) || !old?.passed {
                    return None;
                }
                cases.insert(name.clone(), old?.cases.get(name)?.clone());
            }
            let hits = cases.get(name)?;
            if !hits.contains(&format!("{owner}#{name}()V")) {
                return None;
            }
        }
        if cases.len() != expected.len() + 1 {
            return None;
        }
        if let Some(old) = old {
            if old.cases.is_empty() {
                // Earlier hits with no method attribution remain class-wide.
                cases.get_mut("")?.extend(old.methods.keys().cloned());
            } else {
                for (name, hits) in &old.cases {
                    if !omitted.contains(name.as_str()) {
                        cases.get_mut(name)?.extend(hits.iter().cloned());
                    }
                }
            }
        }
        Some(cases)
    }
}

/// `path` relative to `root`, after resolving `.` and `..` lexically.
fn relative(root: &Path, path: &str) -> Option<String> {
    let mut parts: Vec<Component> = Vec::new();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let normalized: PathBuf = parts.iter().collect();
    let relative = normalized.strip_prefix(root).ok()?;
    let relative = relative.to_str()?.replace('\\', "/");
    // Sieve's own state and the build tool's scratch files are not test inputs.
    let scratch = [
        "target/surefire",
        "target/failsafe",
        "build/tmp",
        ".gradle/",
    ];
    let skip = relative.is_empty()
        || relative.starts_with(".sieve/")
        || scratch.iter().any(|s| {
            // In the root, or in a module below it.
            relative.find(s).is_some_and(|at| {
                let module = &relative[..at];
                module.is_empty() || module.ends_with('/') && !module.contains("src/")
            })
        });
    (!skip).then_some(relative)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let dir = path.parent().ok_or("No parent directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(&serde_json::to_vec_pretty(value)?)?;
    temp.persist(path)?;
    Ok(())
}

/// A module's name in the one flat directory of records; `%` keeps `a/b` and `a%2Fb` apart.
fn encoded(module: &str) -> String {
    module.replace('%', "%25").replace('/', "%2F")
}

fn record_path(dir: &Path, module: &str, test: &str) -> PathBuf {
    let test = qualified(&encoded(module), test);
    dir.join("records")
        .join(format!("{}.json", test.replace(':', "%3A")))
}

/// Marks jars in the method names and paths the agent reports, and in a record's files those
/// that the build packaged inside the workspace.
const JAR: &str = "jar:";

/// The slot a jar fills on the class path: its file name without the version, so that a bump
/// keeps the slot while a swapped or added artifact changes the set of slots. The version is
/// the name of the repository directory the jar sits in (Maven) or of the one above (Gradle).
// ponytail: file-name slots; two artifacts with one name in different groups share a slot.
fn slot(path: &str) -> String {
    let path = Path::new(path);
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = name.strip_suffix(".jar").unwrap_or(&name).to_owned();
    let dirs = path
        .ancestors()
        .skip(1)
        .take(2)
        .filter_map(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()));
    for version in dirs {
        if let Some((artifact, classifier)) = name.split_once(&format!("-{version}")) {
            return format!("{artifact}{classifier}");
        }
    }
    match name.find(|c: char| c.is_ascii_digit()) {
        Some(i) if i > 1 && name.as_bytes()[i - 1] == b'-' => name[..i - 1].to_owned(),
        _ => name,
    }
}

/// The content hash of a class path jar. Gradle writes its worker jar anew in every user home,
/// with the same entries in another order and with other times, so its entries count.
fn jar_hash(path: &str, bytes: &[u8]) -> String {
    let generated = Path::new(path)
        .file_name()
        .is_some_and(|name| name == "gradle-worker.jar");
    match jar_entries(bytes).filter(|_| generated) {
        Some(mut entries) => {
            entries.sort();
            let lines: Vec<String> = entries
                .iter()
                .map(|(name, crc)| format!("{crc:08x} {name}"))
                .collect();
            bytecode::hash(lines.join("\n").as_bytes())
        }
        None => bytecode::hash(bytes),
    }
}

/// Content hashes of jars, cached by size and modification time in `.sieve/jars.json`.
struct Jars {
    path: PathBuf,
    cache: BTreeMap<String, (u64, u128, String)>,
    dirty: bool,
}

impl Jars {
    fn open(dir: &Path) -> Self {
        let path = dir.join("jars.json");
        Self {
            cache: read_json(&path).unwrap_or_default(),
            path,
            dirty: false,
        }
    }

    fn hash(&mut self, jar: &str) -> Option<String> {
        let meta = fs::metadata(jar).ok()?;
        let modified = meta
            .modified()
            .ok()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        if let Some((len, stamp, hash)) = self.cache.get(jar) {
            if *len == meta.len() && *stamp == modified {
                return Some(hash.clone());
            }
        }
        let hash = jar_hash(jar, &fs::read(jar).ok()?);
        self.cache
            .insert(jar.to_owned(), (meta.len(), modified, hash.clone()));
        self.dirty = true;
        Some(hash)
    }

    /// `(slot, hash)` of every readable jar, sorted.
    fn listing(&mut self, jars: &[String]) -> Vec<(String, String)> {
        let mut listing: Vec<(String, String)> = jars
            .iter()
            .filter_map(|jar| Some((slot(jar), self.hash(jar)?)))
            .collect();
        listing.sort();
        listing
    }

    fn save(&self) -> Result<()> {
        if self.dirty {
            write_json(&self.path, &self.cache)?;
        }
        Ok(())
    }

    /// Size and modification time of every jar seen so far: a jar republished at the same
    /// path, such as a SNAPSHOT, ends the no-build fast path without any build-file edit.
    fn state(&self) -> String {
        let mut h = bytecode::Hasher::default();
        for jar in self.cache.keys() {
            let stamp = fs::metadata(jar).ok().and_then(|meta| {
                let modified = meta.modified().ok()?.duration_since(SystemTime::UNIX_EPOCH);
                Some(format!("{}:{}", meta.len(), modified.ok()?.as_nanos()))
            });
            h.field(jar.as_bytes())
                .field(stamp.as_deref().unwrap_or("missing").as_bytes());
        }
        h.finish()
    }
}

type Listing = Vec<(String, String)>;

fn listing_path(dir: &Path, digest: &str) -> PathBuf {
    dir.join("classpaths").join(format!("{digest}.json"))
}

fn listing_digest(listing: &Listing) -> Option<String> {
    Some(bytecode::hash(&serde_json::to_vec(listing).ok()?))
}

/// Keeps a listing under its digest, for the records made against it.
fn save_listing(dir: &Path, listing: &Listing) -> Result<String> {
    let digest = listing_digest(listing).ok_or("Cannot serialize class path listing")?;
    let path = listing_path(dir, &digest);
    if !path.is_file() {
        write_json(&path, listing)?;
    }
    Ok(digest)
}

/// Why a record's test must run after a build-input change, or `None` when only the contents
/// of jars it never used changed. Anything else that differs between the class paths, such
/// as an added or removed artifact, is not a bump and keeps the full rerun.
fn dependency_change(
    then: Option<&Listing>,
    now: Option<&Listing>,
    record: &Record,
) -> Option<String> {
    let (Some(then), Some(now)) = (then, now) else {
        return Some("Build input changed".into());
    };
    // Listings are sorted, so equal slot sequences mean the same artifacts, each as often.
    let a: Vec<&str> = then.iter().map(|(s, _)| s.as_str()).collect();
    let b: Vec<&str> = now.iter().map(|(s, _)| s.as_str()).collect();
    if a != b {
        let mut diff: Vec<String> = Vec::new();
        for (list, other, sign) in [(&b, &a, '+'), (&a, &b, '-')] {
            let mut seen = other.clone();
            for slot in list {
                match seen.iter().position(|s| s == slot) {
                    Some(i) => {
                        seen.swap_remove(i);
                    }
                    None => diff.push(format!("{sign}{slot}")),
                }
            }
        }
        let more = diff.len().saturating_sub(5);
        diff.truncate(5);
        let more = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        return Some(format!(
            "Build input changed: dependencies added or removed: {}{more}",
            diff.join(", ")
        ));
    }
    let current: BTreeSet<&str> = now.iter().map(|(_, h)| h.as_str()).collect();
    let used = record
        .jars
        .iter()
        .find(|(hash, _)| !current.contains(hash.as_str()) && then.iter().any(|(_, h)| h == *hash));
    used.map(|(_, slot)| format!("Changed dependency: {slot}"))
}

/// `sieve record --workspace PATH --raw FILE`: turns what the agent saw into test records.
pub fn record(args: Vec<String>) -> Result<u8> {
    let options = options(args, &["--workspace", "--raw"])?;
    let workspace = workspace_option(&options)?;
    let raw_path = PathBuf::from(options.get("--raw").ok_or("--raw is required")?);
    let raw: Raw = serde_json::from_slice(&fs::read(&raw_path)?)?;
    let dir = prepare(&workspace)?;
    let _execution = execution_guard(&dir, &raw.session)?;
    let (context, home) = jvm_context(&workspace, &dir);
    let layout = Layout::read(&workspace)?;
    let module = &layout.module(home.as_deref())?;
    let _lock = Lock::acquire(&dir, "lock")?;
    let mut summary = Summary {
        ran: raw
            .tests
            .iter()
            .map(|t| qualified(module, &t.name))
            .collect(),
        dropped: raw.dropped.iter().map(|t| qualified(module, t)).collect(),
        dropped_methods: raw
            .dropped_methods
            .iter()
            .map(|t| qualified(module, t))
            .collect(),
        notes: Vec::new(),
        reliable: false,
    };
    // Without complete evidence only failures are kept; older records stay as they were, and
    // their hashes no longer match whatever changed since.
    let trusted =
        (!raw.parallel || raw.parallel_safe) && raw.errors.is_empty() && !context.is_empty();
    if !raw.selection_note.is_empty() {
        summary.notes.push(raw.selection_note.clone());
    }
    if !raw.evidence {
        for error in &raw.errors {
            summary.notes.push(format!("Agent error: {error}"));
        }
        // Records stay as restored, except that a failed test must run again.
        for test in raw.tests.iter().filter(|t| !t.passed) {
            let path = record_path(&dir, module, &test.name);
            if let Some(mut record) = read_json::<Record>(&path) {
                record.passed = false;
                write_json(&path, &record)?;
            }
        }
        return write_summary(&dir, &raw_path, &raw.session, &summary);
    }
    if context.is_empty() {
        summary
            .notes
            .push("Agent supplied no invocation context; no records kept".into());
    }
    if raw.parallel && !raw.parallel_safe {
        summary
            .notes
            .push("Test classes ran in parallel or a probe failed; no records kept".into());
    } else if raw.parallel {
        summary
            .notes
            .push("Test classes ran in parallel; work outside their own threads counts for all that overlapped".into());
    }
    for error in &raw.errors {
        summary
            .notes
            .push(format!("Agent error, no records kept: {error}"));
    }
    let current = Current::load(&layout, module)?;
    // Class files rewritten while the JVM ran, as by an IDE's build, were not what it tested.
    let started = SystemTime::UNIX_EPOCH + Duration::from_millis(raw.started);
    let trusted = trusted && !(raw.started > 0 && current.newest > started);
    summary.reliable = trusted;
    if raw.started > 0 && current.newest > started {
        summary
            .notes
            .push("Class files changed while the tests ran; no records kept".into());
    }
    let snapshot = current.snapshot();
    let snapshot_id = bytecode::hash(&serde_json::to_vec(&snapshot)?);
    let mut snapshot_used = false;
    let mut jars = Jars::open(&dir);
    let listing = jars.listing(&raw.classpath);
    let classpath = match listing.is_empty() {
        true => String::new(),
        false => save_listing(&dir, &listing)?,
    };
    let on_classpath: BTreeMap<&str, &str> = listing
        .iter()
        .map(|(s, h)| (h.as_str(), s.as_str()))
        .collect();
    let hashes = Hashes::new(&workspace);
    // Any test may have read, or missed, a resource in a jar on its class path.
    let packaged: BTreeSet<String> = raw
        .packaged
        .iter()
        .filter_map(|jar| relative(&workspace, jar))
        .collect();
    let mut outside = Outside {
        outputs: layout.outputs(),
        known: BTreeMap::new(),
    };
    for test in raw.tests {
        let path = record_path(&dir, module, &test.name);
        let hash = current.test_hash(&test.name);
        let kept = read_json::<Record>(&path).filter(|r| r.test == hash && r.context == context);
        if !test.passed {
            let mut record = kept.unwrap_or_else(|| Record {
                test: hash,
                ..Record::default()
            });
            record.passed = false;
            write_json(&path, &record)?;
            continue;
        }
        if !trusted {
            continue;
        }
        // A passing run that probed none of the test's own methods recorded nothing reliable.
        let own = test.name.replace('.', "/");
        let probed = test.methods.iter().any(|m| {
            m.split_once('#').is_some_and(|(owner, _)| {
                owner == own
                    || owner
                        .strip_prefix(own.as_str())
                        .is_some_and(|r| r.starts_with('$'))
            })
        });
        if !probed {
            summary.reliable = false;
            summary.notes.push(format!(
                "{}: no method of the test class was probed; no record kept",
                qualified(module, &test.name)
            ));
            continue;
        }
        if let Some(owner) = test.methods.iter().find_map(|m| {
            let (owner, _) = m.split_once('#').filter(|_| !m.starts_with(JAR))?;
            (!current.digests.contains_key(owner) && outside.holds(owner)).then_some(owner)
        }) {
            // Its later changes would go unnoticed.
            summary.reliable = false;
            summary.notes.push(format!(
                "{}: ran {owner} from a module that impact.json does not list as a dependency \
                 of {module}; no record kept (run sieve refresh)",
                qualified(module, &test.name)
            ));
            continue;
        }
        let mut methods: BTreeSet<&str> = test
            .methods
            .iter()
            .map(String::as_str)
            .filter(|m| !m.starts_with(JAR))
            .collect();
        let mut files: BTreeSet<String> = test
            .files
            .iter()
            .chain(test.methods.iter().filter(|m| m.starts_with(JAR)))
            .filter_map(|f| {
                for prefix in [LISTED, JAR] {
                    if let Some(path) = f.strip_prefix(prefix) {
                        return relative(&workspace, path).map(|p| format!("{prefix}{p}"));
                    }
                }
                // The class loader opens these; their content counts entry by entry.
                relative(&workspace, f).filter(|f| !packaged.contains(f))
            })
            .chain(packaged.iter().map(|p| format!("{JAR}{p}")))
            .collect();
        // Jars outside the class path, such as other agents, are not the build's to bump.
        let mut used: BTreeMap<String, String> = test
            .methods
            .iter()
            .chain(&test.files)
            .filter_map(|m| m.strip_prefix(JAR))
            .filter_map(|jar| {
                let hash = jars.hash(jar)?;
                let slot = on_classpath.get(hash.as_str())?;
                Some((hash, (*slot).to_owned()))
            })
            .collect();
        let mut spring = test.spring;
        if let Some(kept) = &kept {
            methods.extend(kept.methods.keys().map(String::as_str));
            files.extend(kept.files.keys().cloned());
            used.extend(
                kept.jars
                    .iter()
                    .filter(|(hash, _)| on_classpath.contains_key(hash.as_str()))
                    .map(|(h, s)| (h.clone(), s.clone())),
            );
            spring |= kept.spring;
        }
        let prefix = format!("{}#", test.name);
        let omitted: BTreeSet<_> = raw
            .dropped_methods
            .iter()
            .filter_map(|id| id.strip_prefix(&prefix))
            .collect();
        let cases = current
            .case_evidence(&test.name, test.cases, kept.as_ref(), &omitted)
            .unwrap_or_default();
        if !omitted.is_empty() && cases.is_empty() {
            // A partial execution must never certify a sibling whose evidence was lost.
            summary.reliable = false;
            if let Some(mut previous) = kept {
                previous.cases.clear();
                write_json(&path, &previous)?;
            }
            summary.notes.push(format!(
                "{}: incomplete method evidence; retaining previous hashes",
                qualified(module, &test.name)
            ));
            continue;
        }
        let record = Record {
            test: hash,
            cases,
            passed: true,
            jdk: raw.jdk.clone(),
            context: context.clone(),
            spring,
            build: current.build.clone(),
            resources: current.resources.clone(),
            snapshot: snapshot_id.clone(),
            // A method that no longer exists went with a structural change, which reruns it.
            methods: methods
                .into_iter()
                .filter_map(|m| Some((m.to_owned(), current.method(m)?.clone())))
                .collect(),
            files: files
                .into_iter()
                .map(|f| {
                    let hash = hashes.of(&f);
                    (f, hash)
                })
                .collect(),
            classpath: classpath.clone(),
            jars: used,
        };
        snapshot_used = true;
        save_settings(&dir, &hashes, &record)?;
        write_json(&path, &record)?;
    }
    if snapshot_used {
        let path = dir.join("snapshots").join(format!("{snapshot_id}.json"));
        if !path.is_file() {
            write_json(&path, &snapshot)?;
        }
    }
    jars.save()?;
    collect_garbage(&dir)?;
    write_summary(&dir, &raw_path, &raw.session, &summary)
}

/// Leaves what a test JVM ran for the `run` that started it.
fn write_summary(dir: &Path, raw_path: &Path, session: &str, summary: &Summary) -> Result<u8> {
    let name = raw_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("raw")
        .replacen("raw", "summary", 1);
    let run = run_dir(dir, session);
    fs::create_dir_all(&run)?;
    write_json(&run.join(format!("{name}.json")), summary)?;
    Ok(0)
}

/// Tells project classes that a module's records cannot follow from generated ones, which have
/// no class file.
struct Outside {
    outputs: Vec<(PathBuf, bool)>,
    known: BTreeMap<String, bool>,
}

impl Outside {
    fn holds(&mut self, owner: &str) -> bool {
        if let Some(known) = self.known.get(owner) {
            return *known;
        }
        let file = format!("{owner}.class");
        let found = self
            .outputs
            .iter()
            .any(|(dir, _)| dir.join(&file).is_file());
        self.known.insert(owner.into(), found);
        found
    }
}

/// Removes snapshots that no record refers to any more.
fn collect_garbage(dir: &Path) -> Result<()> {
    let mut used = BTreeSet::new();
    for entry in fs::read_dir(dir.join("records"))? {
        if let Some(record) = read_json::<RecordInputs>(&entry?.path()) {
            used.insert(format!("{}.json", record.snapshot));
            used.insert(format!("{}.json", record.classpath));
            for hash in record.files.values() {
                used.insert(settings_name(hash));
            }
        }
    }
    for sub in ["snapshots", "settings", "classpaths"] {
        for entry in fs::read_dir(dir.join(sub))? {
            let entry = entry?;
            if !used.contains(entry.file_name().to_string_lossy().as_ref()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    Ok(())
}

/// The file name under `.sieve/settings` for a recorded hash.
fn settings_name(hash: &str) -> String {
    format!("{}.json", hash.replace(':', "-"))
}

/// The names in a directory listing, as [`listing_hash`] counts them.
fn listing(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".class"))
        .collect();
    names.sort();
    names
}

/// Keeps the keys of each configuration file and the names of each migration directory a
/// record read, by hash, so that a later edit can be narrowed to what it changed.
fn save_settings(dir: &Path, hashes: &Hashes, record: &Record) -> Result<()> {
    let workspace = hashes.workspace;
    for (file, hash) in &record.files {
        if !file.starts_with(LISTED) && !settings::is_config(file) {
            continue;
        }
        let path = dir.join("settings").join(settings_name(hash));
        if hash == "-" || path.is_file() || hashes.of(file) != *hash {
            continue;
        }
        if let Some(listed) = file.strip_prefix(LISTED) {
            let names = listing(&workspace.join(listed));
            if settings::is_migrations(&names) {
                let names: BTreeMap<String, String> =
                    names.into_iter().map(|n| (n, String::new())).collect();
                write_json(&path, &names)?;
            }
            continue;
        }
        let Ok(text) = fs::read_to_string(workspace.join(file)) else {
            continue;
        };
        if let Some(keys) = settings::flatten(file, &text) {
            write_json(&path, &keys)?;
        }
    }
    Ok(())
}

/// The keys of a configuration file at a recorded hash: none for a file that did not exist.
fn settings_at(
    dir: &Path,
    workspace: &Path,
    file: &str,
    hash: &str,
) -> Option<BTreeMap<String, String>> {
    if hash == "-" {
        return Some(BTreeMap::new());
    }
    if recorded_hash(workspace, file) == hash {
        let text = fs::read_to_string(workspace.join(file)).ok()?;
        return settings::flatten(file, &text);
    }
    read_json(&dir.join("settings").join(settings_name(hash)))
}

/// Project supertypes and subtypes of `classes`, transitively, including themselves. Test
/// classes extending them are left out: only JUnit instantiates those.
fn hierarchy<'a>(classes: &BTreeSet<&'a str>, shapes: &'a Snapshot) -> BTreeSet<&'a str> {
    let mut subtypes: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (name, shape) in shapes {
        for sup in &shape.supers {
            subtypes.entry(sup).or_default().push(name);
        }
    }
    let mut out = BTreeSet::new();
    for &start in classes {
        let Some((key, _)) = shapes.get_key_value(start) else {
            continue;
        };
        for up in [true, false] {
            let mut seen = BTreeSet::new();
            let mut stack = vec![key.as_str()];
            while let Some(name) = stack.pop() {
                if !seen.insert(name) {
                    continue;
                }
                out.insert(name);
                if up {
                    let supers = shapes.get(name).into_iter().flat_map(|s| s.supers.iter());
                    stack.extend(
                        supers.filter_map(|s| {
                            shapes.get_key_value(s.as_str()).map(|(k, _)| k.as_str())
                        }),
                    );
                } else {
                    let subs = subtypes.get(name).into_iter().flatten().copied();
                    stack.extend(subs.filter(|s| !shapes.get(*s).is_some_and(|s| s.test)));
                }
            }
        }
    }
    out
}

/// Spring wiring that changed since a snapshot: which tests may load it differently.
struct Wiring {
    /// A removed component, or one static analysis cannot place: every context test runs.
    all: Option<String>,
    selected: BTreeMap<String, String>,
    added: BTreeSet<String>,
    /// Classes whose users run, with the reason: components whose changes stay inside them.
    classes: BTreeMap<String, String>,
    /// Existing concrete methods whose annotation values changed without changing the API.
    members: BTreeMap<String, BTreeSet<String>>,
    /// Changes that only a context start shows when they break it.
    startup: BTreeSet<String>,
}

/// What a change to a component's annotations can affect.
#[derive(PartialEq, PartialOrd)]
enum Effect {
    /// Calls to the component itself.
    Local,
    /// Requests that the changed handler's path patterns may now match.
    Route,
    /// Anything in the context: listeners, bean definitions, lifecycle callbacks, advice.
    Global,
}

/// Annotations whose effect is limited to calls of the annotated class or member.
const LOCAL_ANNOTATIONS: &[&str] = &[
    "org/springframework/stereotype/Service",
    "org/springframework/stereotype/Component",
    "org/springframework/stereotype/Repository",
    "org/springframework/transaction/annotation/",
    "jakarta/transaction/Transactional",
    "javax/transaction/Transactional",
    "org/springframework/security/access/prepost/",
    "org/springframework/security/access/annotation/Secured",
    "jakarta/annotation/security/",
    "javax/annotation/security/",
    "org/springframework/cache/annotation/Cacheable",
    "org/springframework/cache/annotation/CachePut",
    "org/springframework/cache/annotation/CacheEvict",
    "org/springframework/cache/annotation/Caching",
    "org/springframework/validation/annotation/Validated",
    "jakarta/validation/",
    "javax/validation/",
    "org/springframework/beans/factory/annotation/Value",
    "org/springframework/beans/factory/annotation/Qualifier",
    "org/springframework/beans/factory/annotation/Autowired",
    "org/springframework/web/bind/annotation/PathVariable",
    "org/springframework/web/bind/annotation/RequestParam",
    "org/springframework/web/bind/annotation/RequestBody",
    "org/springframework/web/bind/annotation/RequestHeader",
    "org/springframework/web/bind/annotation/RequestPart",
    "org/springframework/web/bind/annotation/CookieValue",
    "org/springframework/web/bind/annotation/ResponseStatus",
    "org/springframework/web/bind/annotation/ResponseBody",
    "org/springframework/format/annotation/",
    "org/springframework/scheduling/annotation/Async",
    "org/springframework/retry/annotation/",
    "org/springframework/lang/",
    "org/springframework/data/annotation/",
    "org/springframework/data/jpa/repository/Query",
    "org/springframework/data/jpa/repository/Modifying",
    "org/springframework/data/repository/query/Param",
    "jakarta/persistence/",
    "javax/persistence/",
    "org/hibernate/annotations/",
    "com/fasterxml/jackson/annotation/",
    "io/micrometer/",
    "org/jetbrains/annotations/",
    "jakarta/annotation/Nullable",
    "jakarta/annotation/Nonnull",
    "javax/annotation/Nullable",
    "javax/annotation/Nonnull",
    "kotlin/",
    "java/lang/Deprecated",
    "java/lang/SafeVarargs",
    "java/lang/FunctionalInterface",
];

/// Value edits confined to an invocation; bean/serialization mappings remain class-level.
const MEMBER_ANNOTATIONS: &[&str] = &[
    "org/springframework/transaction/annotation/Transactional",
    "jakarta/transaction/Transactional",
    "javax/transaction/Transactional",
    "org/springframework/security/access/prepost/",
    "org/springframework/security/access/annotation/Secured",
    "jakarta/annotation/security/",
    "javax/annotation/security/",
    "org/springframework/cache/annotation/",
    "org/springframework/scheduling/annotation/Async",
    "org/springframework/retry/annotation/",
    "org/springframework/web/bind/annotation/PathVariable",
    "org/springframework/web/bind/annotation/RequestParam",
    "org/springframework/web/bind/annotation/RequestBody",
    "org/springframework/web/bind/annotation/RequestHeader",
    "org/springframework/web/bind/annotation/RequestPart",
    "org/springframework/web/bind/annotation/CookieValue",
    "org/springframework/web/bind/annotation/ResponseStatus",
    "org/springframework/web/bind/annotation/ResponseBody",
];

/// Library supertypes that no injection point or framework callback looks for.
const INERT_SUPERTYPES: &[&str] = &[
    "java/lang/Object",
    "java/lang/Record",
    "java/lang/Enum",
    "java/io/Serializable",
    "java/lang/Comparable",
    "java/lang/Cloneable",
    "org/springframework/data/",
    "kotlin/jvm/internal/markers/",
];

fn listed(name: &str, list: &[&str]) -> bool {
    list.iter()
        .any(|p| name == *p || p.ends_with('/') && name.starts_with(p))
}

impl Current {
    fn class(&self, name: &str) -> Option<&classes::Class> {
        self.index.get(name).map(|&i| &self.classes[i])
    }

    /// What an annotation on a component can affect. Project annotations, such as one an
    /// aspect's pointcut names, are local when their own annotations are.
    fn effect(&self, annotation: &str) -> Effect {
        if bytecode::mapping(annotation) {
            return Effect::Route;
        }
        if listed(annotation, LOCAL_ANNOTATIONS) {
            return Effect::Local;
        }
        match self.class(annotation) {
            Some(class) if class.annotation => {
                let meta = class.annotations.iter().all(|a| {
                    a.name.starts_with("java/lang/annotation/")
                        || a.name.starts_with("kotlin/annotation/")
                        || listed(&a.name, LOCAL_ANNOTATIONS)
                });
                if meta {
                    Effect::Local
                } else {
                    Effect::Global
                }
            }
            _ => Effect::Global,
        }
    }

    /// Whether every constructor and the static initializer of `class` is plain.
    fn plain(&self, class: &str, now: &Snapshot) -> bool {
        let (Some(digest), Some(shape)) = (self.digests.get(class), now.get(class)) else {
            return false;
        };
        digest
            .methods
            .keys()
            .filter(|m| construction(m))
            .all(|m| shape.plain.contains(m))
    }
}

/// Whether a method key (`name(descriptor)`) constructs or initializes its class.
fn construction(method: &str) -> bool {
    method.starts_with("<init>(") || method.starts_with("<clinit>(")
}

/// Whether two request-mapping patterns can match the same path.
fn overlap(a: &str, b: &str) -> bool {
    let rest = |s: &str| s.contains("**") || s.starts_with("{*");
    let wild = |s: &str| s.contains(['{', '*', '?']);
    let (x, y): (Vec<&str>, Vec<&str>) = (
        a.split('/').filter(|s| !s.is_empty()).collect(),
        b.split('/').filter(|s| !s.is_empty()).collect(),
    );
    for i in 0..x.len().max(y.len()) {
        match (x.get(i), y.get(i)) {
            (Some(s), Some(t)) => {
                if rest(s) || rest(t) {
                    return true;
                }
                if s != t && !wild(s) && !wild(t) {
                    return false;
                }
            }
            (Some(s), None) | (None, Some(s)) => return rest(s),
            (None, None) => break,
        }
    }
    true
}

fn wiring(then: &Snapshot, now: &Snapshot, current: &Current, workspace: &Path) -> Wiring {
    let mut wiring = Wiring {
        all: None,
        selected: BTreeMap::new(),
        added: now
            .keys()
            .filter(|n| !then.contains_key(*n))
            .cloned()
            .collect(),
        classes: BTreeMap::new(),
        members: BTreeMap::new(),
        startup: BTreeSet::new(),
    };
    let names: BTreeSet<&String> = then.keys().chain(now.keys()).collect();
    let mut changed = BTreeSet::new();
    let mut patterns = BTreeSet::new();
    for name in names {
        let (a, b) = (then.get(name), now.get(name));
        let component = a.is_some_and(|s| s.component) || b.is_some_and(|s| s.component);
        let differs = a.map(|s| (&s.wiring, s.component)) != b.map(|s| (&s.wiring, s.component));
        // Older snapshots counted context tests as components.
        if !component || !differs || current.context_test(&name.replace('/', ".")) {
            continue;
        }
        let Some(b) = b else {
            wiring.all = Some(format!("Spring component removed: {name}"));
            continue;
        };
        let reason = format!("Spring wiring changed: {name}");
        let mut members = BTreeSet::new();
        let narrowed = match a.filter(|a| a.component) {
            // The same declaration: only constructors or annotated members changed.
            Some(a) if b.component && !a.declared.is_empty() && a.declared == b.declared => {
                let mut effect = Effect::Local;
                for key in a.wired.keys().chain(b.wired.keys()) {
                    let (x, y) = (a.wired.get(key), b.wired.get(key));
                    if x == y {
                        continue;
                    }
                    members.insert(key.clone());
                    for annotation in x.into_iter().chain(y).flat_map(|w| &w.annotations) {
                        if x.zip(y).is_some_and(|(x, y)| {
                            x.values
                                .get(annotation)
                                .is_some_and(|value| y.values.get(annotation) == Some(value))
                        }) {
                            continue;
                        }
                        let found = current.effect(annotation);
                        if found == Effect::Route {
                            patterns.extend(a.routes.get(key).into_iter().flatten().cloned());
                            patterns.extend(b.routes.get(key).into_iter().flatten().cloned());
                        }
                        if found > effect {
                            effect = found;
                        }
                    }
                }
                effect != Effect::Global
            }
            Some(_) => false,
            None => added(
                name,
                b,
                current,
                then,
                now,
                &reason,
                &mut wiring,
                &mut patterns,
            ),
        };
        if narrowed {
            let member_only = a.is_some_and(|a| {
                !a.structure.is_empty()
                    && a.structure == b.structure
                    && a.injection == b.injection
                    && !members.is_empty()
                    && members.iter().all(|key| {
                        !key.starts_with("field ")
                            && a.wired
                                .get(key)
                                .zip(b.wired.get(key))
                                .is_some_and(|(x, y)| {
                                    x.annotations == y.annotations
                                        && !x.values.is_empty()
                                        && x.values.keys().eq(y.values.keys())
                                        && x.values != y.values
                                        && x.values.iter().all(|(a, value)| {
                                            y.values.get(a) == Some(value)
                                                || listed(a, MEMBER_ANNOTATIONS)
                                        })
                                })
                    })
            }) && current.class(name).is_some_and(|c| !c.abstract_);
            // Interfaces and abstract classes run no code of their own for the members
            // Spring implements, such as repository queries: callers of those members do.
            if !member_only && !current.class(name).is_some_and(|c| c.abstract_) {
                members.clear();
            }
            let mut owners = if member_only {
                hierarchy(&BTreeSet::from([name.as_str()]), now)
            } else {
                BTreeSet::from([name.as_str()])
            };
            while let Some(sub) = current.classes.iter().find(|c| {
                !members.is_empty()
                    && !owners.contains(c.name.as_str())
                    && c.supers.iter().any(|s| owners.contains(s.as_str()))
            }) {
                owners.insert(&sub.name);
            }
            for key in &members {
                let calls: Vec<String> = owners.iter().map(|o| format!("{o}#{key}")).collect();
                let calling = current
                    .classes
                    .iter()
                    .filter(|c| calls.iter().any(|call| c.calls.contains(call)));
                for class in calling {
                    wiring
                        .classes
                        .entry(class.name.clone())
                        .or_insert_with(|| format!("{reason}#{key}"));
                }
            }
            if member_only {
                wiring.members.insert(name.clone(), members);
            } else {
                wiring.classes.insert(name.clone(), reason.clone());
            }
            wiring.startup.insert(reason);
        } else {
            changed.insert(name.clone());
        }
    }
    // Handlers whose paths may now be matched differently.
    for snapshot in [then, now] {
        for (name, shape) in snapshot {
            let routes = shape.routes.values().flatten();
            if let Some(route) = routes
                .clone()
                .find(|r| patterns.iter().any(|p| overlap(p, r)))
            {
                wiring
                    .classes
                    .entry(name.clone())
                    .or_insert_with(|| format!("Request mapping changed near {route}"));
            }
        }
    }
    if changed.is_empty() || wiring.all.is_some() {
        return wiring;
    }
    let label: Vec<&str> = changed.iter().take(3).map(String::as_str).collect();
    let more = changed.len().saturating_sub(3);
    let more = if more > 0 {
        format!(" and {more} more")
    } else {
        String::new()
    };
    let label = format!("{}{more}", label.join(", "));
    match classes::affected_by(
        &current.classes,
        classes::Changes::Classes(&changed),
        workspace,
        None,
    ) {
        Ok(classes::Impact::Tests { selected, .. }) => {
            for test in selected {
                wiring
                    .selected
                    .insert(test, format!("Spring wiring changed: {label}"));
            }
        }
        Ok(classes::Impact::Fallback(reason)) => {
            wiring.all = Some(format!("Spring wiring changed: {reason}"))
        }
        Err(error) => wiring.all = Some(format!("Spring wiring changed: {error}")),
    }
    wiring
}

/// Whether a component added since the snapshot affects only what can reach it: plain
/// stereotypes and local annotations, no library supertype a framework looks for. Its
/// project supertypes' other implementations and their callers are affected, since
/// injection points of those types may now receive it.
#[allow(clippy::too_many_arguments)]
fn added(
    name: &str,
    shape: &Shape,
    current: &Current,
    then: &Snapshot,
    now: &Snapshot,
    reason: &str,
    wiring: &mut Wiring,
    patterns: &mut BTreeSet<String>,
) -> bool {
    let Some(class) = current.class(name) else {
        return false;
    };
    let mut affected = BTreeSet::new();
    let mut stack: Vec<&str> = class.supers.iter().map(String::as_str).collect();
    while let Some(sup) = stack.pop() {
        match current.class(sup) {
            Some(project) => {
                if affected.insert(sup.to_owned()) {
                    stack.extend(project.supers.iter().map(String::as_str));
                }
            }
            None if listed(sup, INERT_SUPERTYPES) => {}
            None => return false,
        }
    }
    let annotations = class.annotations.iter().map(|a| a.name.as_str()).chain(
        shape
            .wired
            .values()
            .flat_map(|w| w.annotations.iter().map(String::as_str)),
    );
    for annotation in annotations {
        let controller = matches!(
            annotation,
            "org/springframework/web/bind/annotation/RestController"
                | "org/springframework/stereotype/Controller"
        );
        match current.effect(annotation) {
            Effect::Global if !controller => return false,
            _ => {}
        }
    }
    patterns.extend(shape.routes.values().flatten().cloned());
    for sup in affected.clone() {
        for snapshot in [then, now] {
            for (other, s) in snapshot {
                if s.supers.contains(&sup) {
                    affected.insert(other.clone());
                }
            }
        }
        for caller in current.classes.iter().filter(|c| c.uses.contains(&sup)) {
            affected.insert(caller.name.clone());
        }
    }
    for other in affected {
        wiring
            .classes
            .entry(other)
            .or_insert_with(|| format!("{reason}, which shares its supertype"));
    }
    true
}

struct Decider<'a> {
    workspace: &'a Path,
    hashes: Hashes<'a>,
    dir: PathBuf,
    current: Current,
    now: Snapshot,
    snapshots: BTreeMap<String, Option<(Snapshot, Wiring)>>,
    /// Changes skipped for some test that only a context start shows when they break it.
    startup: BTreeSet<String>,
    /// Whether the last checked test skipped such a change.
    pending: bool,
    /// Per configuration file and recorded hash: what [`settings_reach`] found.
    settings: BTreeMap<(String, String), std::result::Result<Reach, String>>,
    /// The test class path's jars as the agent sees them now.
    classpath: Option<Listing>,
    /// Listings by digest, as records refer to them.
    listings: BTreeMap<String, Option<Listing>>,
}

/// The project classes that name a changed key, with the key, and whether the change could
/// stop a context from starting.
struct Reach {
    consumers: BTreeMap<String, String>,
    startup: bool,
}

/// What a change to a configuration file or migration directory since `hash` reaches, or
/// why every test reading it runs: an unreadable file, a key no project class names, which
/// the framework or a library may read, or migrations that change existing tables.
fn settings_reach(
    dir: &Path,
    workspace: &Path,
    current: &Current,
    file: &str,
    hash: &str,
) -> std::result::Result<Reach, String> {
    let resource = format!("Changed resource: {file}");
    if let Some(listed) = file.strip_prefix(LISTED) {
        let then: BTreeMap<String, String> =
            read_json(&dir.join("settings").join(settings_name(hash))).ok_or(resource.clone())?;
        let then: Vec<String> = then.into_keys().collect();
        let path = workspace.join(listed);
        let now = listing(&path);
        let read = |name: &str| fs::read_to_string(path.join(name)).ok();
        if settings::is_migrations(&then) && settings::inert_migrations(&then, &now, read) {
            return Ok(Reach {
                consumers: BTreeMap::new(),
                startup: true,
            });
        }
        return Err(resource);
    }
    if !settings::is_config(file) {
        return Err(resource);
    }
    let then = settings_at(dir, workspace, file, hash).ok_or_else(|| resource.clone())?;
    let now = settings_at(dir, workspace, file, &recorded_hash(workspace, file)).ok_or(resource)?;
    let mut consumers = BTreeMap::new();
    let changed = settings::changed(&then, &now);
    for key in &changed {
        let found = settings::consumers(key, &current.classes);
        if found.is_empty() {
            return Err(format!(
                "Changed configuration {key} in {file}, read by the framework"
            ));
        }
        for i in found {
            consumers
                .entry(current.classes[i].name.clone())
                .or_insert_with(|| key.clone());
        }
    }
    Ok(Reach {
        consumers,
        startup: !changed.is_empty(),
    })
}

/// What the agent saw of the test JVM at discovery, sent on standard input rather than in a
/// file: property values may carry credentials.
#[derive(Deserialize)]
struct Inputs {
    /// The agent options `agent_option` wrote.
    options: BTreeMap<String, String>,
    properties: BTreeMap<String, String>,
    /// The JVM's own arguments, unless it could not list them.
    arguments: Option<Vec<String>>,
}

/// Classpath and command point at fresh Surefire booter files; compressed-oops placement
/// varies with ASLR; Gradle numbers its test workers per daemon. Project output and the JDK
/// are checked separately.
const VOLATILE: &[&str] = &[
    "java.class.path",
    "sun.java.command",
    "surefire.real.class.path",
    "surefire.test.class.path",
    "java.vm.compressedOopsMode",
    "org.gradle.test.worker",
    "maven.ext.class.path",
    "sieve.skip",
];

/// Properties that jgitver and git-commit-id-maven-plugin set per commit and per dirty tree.
/// Surefire passes Maven's project properties to the test JVM, so the first edit after a
/// commit would otherwise invalidate every record. Other `git.*` properties still count.
fn stamped_by_git(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "jgitver.",
        "git.build.",
        "git.closest.tag.",
        "git.commit.",
        "git.local.branch.",
    ];
    const NAMES: &[&str] = &[
        "git.branch",
        "git.dirty",
        "git.tag",
        "git.tags",
        "git.total.commit.count",
    ];
    NAMES.contains(&name) || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// Portable records leave out the host's identity, which tests do not depend on; the JDK is
/// checked separately. Locations inside other properties become placeholders instead.
const HOST: &[&str] = &[
    "user.name",
    "os.version",
    "java.library.path",
    "http.nonProxyHosts",
    "ftp.nonProxyHosts",
    "socksNonProxyHosts",
    "apple.awt.application.name",
];

/// The test-JVM context digest from the agent's inputs on standard input, or empty without
/// them, and the directory of the module it tests. Also lists the context's inputs in
/// `contexts/` for `context_change`.
fn jvm_context(workspace: &Path, dir: &Path) -> (String, Option<String>) {
    let Ok(inputs) = serde_json::from_reader::<_, Inputs>(std::io::stdin().lock()) else {
        return (String::new(), None);
    };
    // Sieve's init script sets the first on Gradle, Surefire and Failsafe the second.
    let home = ["sieve.module", "basedir", "user.dir"]
        .iter()
        .find_map(|name| inputs.properties.get(*name))
        .cloned();
    (context_digest(workspace, dir, &inputs), home)
}

fn context_digest(workspace: &Path, dir: &Path, inputs: &Inputs) -> String {
    let option = |key: &str| inputs.options.get(key).map_or("", String::as_str);
    let portable = option("portable") == "true";
    let ignored: Vec<&str> = option("ignore_properties")
        .split(',')
        .filter(|p| !p.is_empty())
        .collect();
    let ignored = |name: &str| {
        VOLATILE.contains(&name)
            || stamped_by_git(name)
            || ignored.iter().any(|p| match p.strip_suffix('*') {
                Some(prefix) => name.starts_with(prefix),
                None => name == *p,
            })
            || portable && HOST.contains(&name)
    };
    // Locations that differ between machines and checkouts, longest first.
    let mut locations: Vec<(String, &str)> = Vec::new();
    if portable {
        let separator = std::path::MAIN_SEPARATOR_STR;
        let workspaces = [option("workspace").to_owned(), plain(workspace)];
        let properties = [
            ("localRepository", "${repository}"),
            ("maven.repo.local", "${repository}"),
            ("java.home", "${java.home}"),
            ("user.home", "${home}"),
            ("java.io.tmpdir", "${tmp}"),
        ]
        .into_iter()
        .filter_map(|(name, placeholder)| {
            Some((inputs.properties.get(name)?.clone(), placeholder))
        });
        for (path, placeholder) in workspaces
            .into_iter()
            .map(|w| (w, "${workspace}"))
            .chain(properties)
        {
            let path = path.strip_suffix(separator).unwrap_or(&path).to_owned();
            if path.len() > 1 && !locations.iter().any(|(p, _)| *p == path) {
                locations.push((path, placeholder));
            }
        }
        locations.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
    }
    let placeholders = |value: &str| {
        locations
            .iter()
            .fold(value.to_owned(), |v, (path, placeholder)| {
                v.replace(path, placeholder)
            })
    };
    let mut values = BTreeMap::new();
    values.insert("invocation".to_owned(), option("context").to_owned());
    for (name, value) in &inputs.properties {
        if !ignored(name) {
            values.insert(format!("property:{name}"), placeholders(value));
        }
    }
    for name in option("record_env").split(',').filter(|n| !n.is_empty()) {
        let value = env::var_os(name).map_or("absent".into(), |v| {
            format!("present:{}", v.to_string_lossy())
        });
        values.insert(format!("env:{name}"), value);
    }
    // Agents may transform project bytecode even when their path and JVM options stay fixed.
    let cwd = inputs
        .properties
        .get("user.dir")
        .map_or(workspace, Path::new);
    for path in external_agents(inputs.arguments.as_deref().unwrap_or_default(), cwd) {
        let Ok(bytes) = fs::read(&path) else {
            return String::new();
        };
        let path = path.to_string_lossy().into_owned();
        values.insert(
            format!("agent:{}", placeholders(&path)),
            bytecode::hash(&bytes),
        );
        let agents = dir.join("agents");
        if fs::create_dir_all(&agents).is_err()
            || write_json(
                &agents.join(format!("{}.json", bytecode::hash(path.as_bytes()))),
                &path,
            )
            .is_err()
        {
            return String::new();
        }
    }
    // Without system properties, listed on their own, and without Sieve's agent.
    let arguments = inputs
        .arguments
        .as_ref()
        .map_or("unavailable".into(), |arguments| {
            arguments
                .iter()
                .filter(|a| {
                    !(a.starts_with("-D")
                        || a.starts_with("-javaagent:") && a.contains("sieve-agent.jar"))
                })
                .map(|a| placeholders(a))
                .collect::<Vec<_>>()
                .join(" ")
        });
    values.insert("jvm:arguments".into(), arguments);
    let mut h = bytecode::Hasher::default();
    for (_, bytes) in JARS {
        h.field(bytes);
    }
    for (name, value) in &values {
        h.field(name.as_bytes()).field(value.as_bytes());
    }
    let digest = h.finish();
    describe(dir, &digest, &values);
    digest
}

fn external_agents(arguments: &[String], cwd: &Path) -> Vec<PathBuf> {
    arguments
        .iter()
        .filter_map(|arg| arg.strip_prefix("-javaagent:"))
        .map(|agent| agent.split_once('=').map_or(agent, |(path, _)| path))
        .filter(|path| {
            Path::new(path)
                .file_name()
                .is_none_or(|name| name != "sieve-agent.jar")
        })
        .map(|path| cwd.join(path))
        .collect()
}

/// Previously observed agent paths also invalidate the no-build shortcut after replacement.
fn agent_inputs(dir: &Path) -> Result<String> {
    let mut values = BTreeMap::new();
    let agents = dir.join("agents");
    if agents.is_dir() {
        for entry in fs::read_dir(agents)? {
            let path = entry?.path();
            if path.extension().is_some_and(|e| e == "json") {
                let agent: String = serde_json::from_slice(&fs::read(path)?)?;
                values.insert(agent.clone(), file_hash(Path::new(&agent)));
            }
        }
    }
    Ok(bytecode::hash(&serde_json::to_vec(&values)?))
}

/// Lists the context's inputs by name with a digest of each value, so that `context_change`
/// can name what changed. Values are not stored: properties may carry names or credentials.
fn describe(dir: &Path, digest: &str, values: &BTreeMap<String, String>) {
    let file = dir.join("contexts").join(format!("{digest}.txt"));
    if file.exists() {
        return;
    }
    let text: String = values
        .iter()
        .map(|(name, value)| {
            format!(
                "{} {}\n",
                bytecode::hash(value.as_bytes()),
                name.replace(['\n', '\r'], " ")
            )
        })
        .collect();
    // Diagnostics only; selection does not depend on the description.
    let _ = (|| -> Result<()> {
        fs::create_dir_all(dir.join("contexts"))?;
        let mut temp = tempfile::NamedTempFile::new_in(dir.join("contexts"))?;
        temp.write_all(text.as_bytes())?;
        temp.persist(&file)?;
        Ok(())
    })();
}

/// Names the inputs that differ between two test-JVM contexts, from the descriptions
/// `describe` writes to `contexts/`: each input's name with a digest of its value.
fn context_change(dir: &Path, old: &str, new: &str) -> String {
    const CHANGED: &str = "Invocation, JVM properties or declared environment changed";
    let read = |digest: &str| -> Option<BTreeMap<String, String>> {
        if digest.is_empty() || !digest.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let text = fs::read_to_string(dir.join("contexts").join(format!("{digest}.txt"))).ok()?;
        Some(
            text.lines()
                .filter_map(|line| line.split_once(' '))
                .map(|(hash, name)| (name.to_owned(), hash.to_owned()))
                .collect(),
        )
    };
    let (Some(old), Some(new)) = (read(old), read(new)) else {
        return CHANGED.into();
    };
    let names: Vec<String> = old
        .keys()
        .chain(new.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| old.get(*name) != new.get(*name))
        .map(|name| match name.as_str() {
            "invocation" => "the sieve invocation (build arguments, speed-ups, Java/Maven \
                             environment)"
                .to_owned(),
            name => name
                .strip_prefix("property:")
                .or_else(|| name.strip_prefix("env:"))
                .unwrap_or(name)
                .to_owned(),
        })
        .collect();
    match names.len() {
        0 => CHANGED.into(),
        1..=5 => format!("{CHANGED}: {}", names.join(", ")),
        n => format!("{CHANGED}: {} and {} more", names[..5].join(", "), n - 5),
    }
}

impl Decider<'_> {
    /// Only refine a body-change decision. A second changed input can affect a sibling.
    fn unchanged_cases(&self, test: &str, record: &Record) -> Option<BTreeSet<String>> {
        let current = &self.current;
        if record.spring
            || record.build != current.build
            || record.resources != current.resources
            || listing_digest(self.classpath.as_ref()?)? != record.classpath
            || record
                .files
                .iter()
                .any(|(path, hash)| self.hashes.of(path) != *hash)
        {
            return None;
        }
        let inventory = current.case_inventory(test)?;
        let shared = record.cases.get("")?;
        if record.cases.len() != inventory.len() + 1 {
            return None;
        }
        let mut changed = BTreeSet::new();
        for (key, hash) in &record.methods {
            if current.method(key)? != hash {
                let (owner, name) = key.split_once('#')?;
                if construction(name) || current.class(owner)?.test || shared.contains(key) {
                    return None;
                }
                changed.insert(key);
            }
        }
        let owner = test.replace('.', "/");
        let mut uncovered = changed.clone();
        let mut skipped = BTreeSet::new();
        for name in &inventory {
            let hits = record.cases.get(name)?;
            if !hits.contains(&format!("{owner}#{name}()V")) {
                return None;
            }
            if changed.iter().any(|key| hits.contains(*key)) {
                // A static initializer may have populated state subsequently used by siblings.
                if hits.iter().any(|key| key.ends_with("#<clinit>()V")) {
                    return None;
                }
                uncovered.retain(|key| !hits.contains(*key));
            } else {
                skipped.insert(format!("{test}#{name}"));
            }
        }
        (uncovered.is_empty() && skipped.len() < inventory.len()).then_some(skipped)
    }

    /// Why the test must run, or `None` when its record shows that nothing it used changed.
    fn check(
        &mut self,
        test: &str,
        record: &Record,
        jdk: &str,
        context: &str,
        skip: &mut BTreeSet<String>,
    ) -> Option<String> {
        self.pending = false;
        let current = &self.current;
        if !record.passed {
            return Some("Failed last time".into());
        }
        if record.jdk != jdk {
            return Some(format!("JDK changed from {}", record.jdk));
        }
        if context.is_empty() || record.context != context {
            return Some(context_change(&self.dir, &record.context, context));
        }
        if record.test != current.test_hash(test) {
            return Some("Test class changed".into());
        }
        // Jars can change without any build-file edit: a republished SNAPSHOT, a dynamic
        // version, `mavenLocal()`. Their listing is compared whenever it differs.
        let jars_changed = self
            .classpath
            .as_ref()
            .is_some_and(|now| Some(record.classpath.as_str()) != listing_digest(now).as_deref());
        if record.build != current.build || jars_changed {
            // A build-input edit that only bumped versions reruns the users of the bumped jars.
            let then = self
                .listings
                .entry(record.classpath.clone())
                .or_insert_with(|| read_json(&listing_path(&self.dir, &record.classpath)))
                .as_ref();
            if let Some(reason) = dependency_change(then, self.classpath.as_ref(), record) {
                return Some(reason);
            }
        }
        // Classes whose code the test ran beyond constructing them. A context constructs
        // every component it loads; constructing one is not using it.
        let used: BTreeSet<&str> = record
            .methods
            .keys()
            .filter_map(|m| m.split_once('#'))
            .filter(|(_, method)| !construction(method))
            .map(|(owner, _)| owner)
            .collect();
        // With the classes used without running code of their own: owners of fields read
        // or written, whose static initializers ran elsewhere, and annotation types,
        // transitively.
        let mut shaped: BTreeSet<&str> = used.clone();
        let mut stack: Vec<&str> = used.iter().copied().collect();
        while let Some(name) = stack.pop() {
            let Some(class) = current.class(name) else {
                continue;
            };
            let annotations = class
                .refs
                .iter()
                .filter(|r| current.class(r).is_some_and(|c| c.annotation));
            for used in class.fields.iter().chain(annotations) {
                if let Some((key, _)) = current.index.get_key_value(used.as_str()) {
                    if shaped.insert(key.as_str())
                        && current.class(key).is_some_and(|c| c.annotation)
                    {
                        stack.push(key.as_str());
                    }
                }
            }
        }
        // A configuration file changes for the tests that use a class naming a changed key, or
        // that construct one through code other than plain field stores.
        let consumer = |class: &str| {
            let ran = record.methods.keys().filter_map(|m| m.split_once('#'));
            let constructed = ran
                .clone()
                .any(|(owner, m)| owner == class && construction(m));
            ran.clone().any(|(owner, m)| {
                owner == class
                    && !construction(m)
                    && !matches!(m, "hashCode()I" | "equals(Ljava/lang/Object;)Z")
            }) || shaped.contains(class) && !used.contains(class)
                || constructed && !current.plain(class, &self.now)
        };
        for (file, hash) in &record.files {
            if self.hashes.of(file) == *hash {
                continue;
            }
            let reach = self
                .settings
                .entry((file.clone(), hash.clone()))
                .or_insert_with(|| settings_reach(&self.dir, self.workspace, current, file, hash));
            let reach = match reach {
                Err(reason) => return Some(reason.clone()),
                Ok(reach) => reach,
            };
            if let Some((class, key)) = reach.consumers.iter().find(|(c, _)| consumer(c)) {
                return Some(format!(
                    "Changed configuration {key} in {file}, read by {class}"
                ));
            }
            if reach.startup {
                self.startup.insert(format!("Changed: {file}"));
                self.pending = true;
            }
        }
        let snapshots = &mut self.snapshots;
        let entry = snapshots.entry(record.snapshot.clone()).or_insert_with(|| {
            let path = self
                .dir
                .join("snapshots")
                .join(format!("{}.json", record.snapshot));
            let then: Snapshot = read_json(&path)?;
            let wiring = wiring(&then, &self.now, current, self.workspace);
            Some((then, wiring))
        });
        let snapshot = entry.as_ref().map(|e| (&e.0, &e.1));
        for (method, hash) in &record.methods {
            if current.method(method) == Some(hash) {
                continue;
            }
            // A plain constructor or static initializer only sets the class's own fields,
            // which reach the test only through code of the class it never ran.
            if let (Some((owner, name)), Some((then, _))) = (method.split_once('#'), snapshot) {
                let confined = construction(name)
                    && !shaped.contains(owner)
                    && then.get(owner).is_some_and(|s| s.plain.contains(name))
                    && current.plain(owner, &self.now);
                if confined {
                    self.startup
                        .insert(format!("Construction changed: {}", owner.replace('/', ".")));
                    self.pending = true;
                    continue;
                }
            }
            if !record.cases.is_empty() && snapshot.is_some_and(|(then, _)| then == &self.now) {
                if let Some(unchanged) = self.unchanged_cases(test, record) {
                    skip.extend(unchanged);
                }
            }
            return Some(format!("Changed method: {method}"));
        }
        if current.context_test(test) && !record.spring {
            return Some("Context test without context evidence".into());
        }
        let Some((then, wiring)) = snapshot else {
            return Some("Record snapshot missing".into());
        };
        for name in shaped.difference(&used) {
            let (a, b) = (then.get(*name), self.now.get(*name));
            if a.map(|s| &s.api) != b.map(|s| &s.api) {
                return Some(format!("Structural change: {name}"));
            }
        }
        let related: BTreeSet<&str> = hierarchy(&used, then)
            .into_iter()
            .chain(hierarchy(&used, &self.now))
            .collect();
        for name in related {
            let (a, b) = (then.get(name), self.now.get(name));
            if a.map(|s| (&s.api, &s.supers)) != b.map(|s| (&s.api, &s.supers))
                && !wiring.members.contains_key(name)
            {
                return Some(format!("Structural change: {name}"));
            }
        }
        for (owner, members) in &wiring.members {
            let owners = hierarchy(&BTreeSet::from([owner.as_str()]), &self.now);
            if let Some(key) = members.iter().find(|key| {
                owners
                    .iter()
                    .any(|owner| record.methods.contains_key(&format!("{owner}#{key}")))
            }) {
                return Some(format!("Spring wiring changed: {owner}#{key}"));
            }
        }
        if let Some(reason) = &wiring.all {
            if current.context_test(test) {
                return Some(reason.clone());
            }
        }
        if let Some(reason) = wiring.selected.get(test) {
            return Some(reason.clone());
        }
        if let Some(reason) = shaped.iter().find_map(|c| wiring.classes.get(*c)) {
            return Some(reason.clone());
        }
        if current.context_test(test) && !wiring.startup.is_empty() {
            self.startup.extend(wiring.startup.iter().cloned());
            self.pending = true;
        }
        let touched = record
            .methods
            .keys()
            .filter_map(|m| m.split_once('#').map(|(owner, _)| owner));
        for name in touched {
            // A class only constructed through plain code ran none of the code naming it.
            if !shaped.contains(name) && current.plain(name, &self.now) {
                continue;
            }
            let refs = current.class(name).map(|c| &c.refs);
            if let Some(added) = wiring
                .added
                .iter()
                .find(|a| refs.is_some_and(|r| r.contains(*a)))
            {
                return Some(format!("Added class named in {name}: {added}"));
            }
        }
        None
    }
}

/// Test classes that reach no change since `base` by static analysis, or `None` when that
/// cannot be established.
fn statically_unreached(
    layout: &Layout,
    module: &str,
    current: &Current,
    base: &str,
) -> Result<Option<BTreeSet<String>>> {
    let Layout { workspace, config } = layout;
    // A single module needs no graph fingerprint: build inputs changed since the base select
    // everything anyway.
    if config.modules.len() > 1 {
        let now = fingerprint::build_inputs_with_logic(workspace, &config.build_logic)?;
        if config.build_fingerprint.as_ref() != Some(&now) {
            return Err("impact.json is out of date; run sieve refresh".into());
        }
    }
    let (changed, prefix, merge_base) = crate::changed_paths(workspace, base)?;
    let mut selection = config.select(changed, &prefix);
    if selection.mode == "MODULES" {
        if !selection.modules.contains(module) {
            return Ok(Some(current.tests()));
        }
        // Classes of other modules are not in `current`, and cannot reach this one's tests.
        let visible = layout.dependencies(module);
        selection.sources.retain(|path| {
            config
                .module_of(path)
                .is_none_or(|owner| owner == module || visible.contains(owner))
        });
    }
    Ok(match selection.mode {
        "NONE" => Some(current.tests()),
        "MODULES" if !selection.sources.iter().any(|p| config.generated_input(p)) => {
            if crate::cosmetic::compare(workspace, &merge_base, &selection.sources)
                .annotation_fallback
                .is_some()
            {
                return Ok(None);
            }
            match classes::affected(&current.classes, &selection.sources, workspace)? {
                classes::Impact::Tests { unselected, .. } => Some(unselected),
                classes::Impact::Fallback(_) => None,
            }
        }
        _ => None,
    })
}

/// `sieve decide --workspace PATH --jdk JDK --out FILE [--base REV]`: writes the top-level
/// test classes that may be dropped, one per line.
pub fn decide(args: Vec<String>) -> Result<u8> {
    let options = options(
        args,
        &[
            "--workspace",
            "--jdk",
            "--out",
            "--base",
            "--session",
            "--classpath",
        ],
    )?;
    let workspace = workspace_option(&options)?;
    let jdk = options.get("--jdk").ok_or("--jdk is required")?;
    let out = PathBuf::from(options.get("--out").ok_or("--out is required")?);
    let dir = prepare(&workspace)?;
    let session = options.get("--session").map_or("", String::as_str);
    let _execution = execution_guard(&dir, session)?;
    let (context, home) = jvm_context(&workspace, &dir);
    let context = &context;
    let layout = Layout::read(&workspace)?;
    let module = &layout.module(home.as_deref())?;
    let classpath = match options.get("--classpath") {
        Some(file) => {
            let jars: Vec<String> = fs::read_to_string(file)?
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect();
            let mut cache = Jars::open(&dir);
            let listing = cache.listing(&jars);
            cache.save()?;
            (!listing.is_empty()).then_some(listing)
        }
        None => None,
    };
    let current = Current::load(&layout, module)?;
    let now = current.snapshot();
    let tests = current.tests();
    let forced: BTreeSet<String> = current
        .classes
        .iter()
        .filter(|class| class.test)
        .map(|class| class.name.replace('/', "."))
        .filter(|name| layout.config.must_run(name))
        .map(|name| name.split('$').next().unwrap().to_owned())
        .collect();
    let mut decider = Decider {
        workspace: &workspace,
        hashes: Hashes::new(&workspace),
        dir: dir.clone(),
        current,
        now,
        snapshots: BTreeMap::new(),
        startup: BTreeSet::new(),
        pending: false,
        settings: BTreeMap::new(),
        classpath,
        listings: BTreeMap::new(),
    };
    let mut unreached = None;
    // Per context test with a record: components it constructed, and methods it ran.
    let mut contexts = BTreeMap::new();
    let mut skip = BTreeSet::new();
    let mut reasons = BTreeMap::new();
    let broken = env::var_os("SIEVE_BROKEN_SELECTOR").is_some();
    if broken {
        eprintln!("sieve: SIEVE_BROKEN_SELECTOR is set: this validation hook drops every test");
    }
    let scanning = crate::classes::scanning_tests(&decider.current.classes);
    for test in &tests {
        if forced.contains(test) {
            reasons.insert(test.clone(), "Always run: matched must_run policy".into());
            continue;
        }
        if decider.current.shapes_suite(test) {
            reasons.insert(
                test.clone(),
                "Always run: TestNG setup, factory or group shared between classes".into(),
            );
            continue;
        }
        if broken {
            // Test hook: a selector that drops everything, which planted bugs must catch.
            skip.insert(test.clone());
            reasons.insert(test.clone(), "SIEVE_BROKEN_SELECTOR".into());
            continue;
        }
        // The probe sees code that ran and files read, not class files a scanner reads: a new
        // class can break an architecture rule without anything in the record changing.
        if scanning.contains(test) {
            reasons.insert(
                test.clone(),
                "Finds classes by scanning; runs on every change".into(),
            );
            continue;
        }
        let reason = match read_json::<Record>(&record_path(&dir, module, test)) {
            Some(record) if decider.current.context_test(test) && record.spring => {
                let components = record
                    .methods
                    .keys()
                    .filter_map(|m| m.split_once('#'))
                    .filter(|(owner, method)| {
                        method.starts_with("<init>(")
                            && decider.now.get(*owner).is_some_and(|s| s.component)
                    })
                    .map(|(owner, _)| owner)
                    .collect::<BTreeSet<_>>()
                    .len();
                let reason = decider.check(test, &record, jdk, context, &mut skip);
                // Its last passing run started the context as it is now.
                let verified = reason.is_none() && !decider.pending;
                contexts.insert(test.clone(), (components, record.methods.len(), verified));
                match reason {
                    Some(reason) => reason,
                    None => {
                        skip.insert(test.clone());
                        "Unchanged test record".into()
                    }
                }
            }
            Some(record) => match decider.check(test, &record, jdk, context, &mut skip) {
                Some(reason) => reason,
                None => {
                    skip.insert(test.clone());
                    "Unchanged test record".into()
                }
            },
            None => {
                let unreached = unreached.get_or_insert_with(|| {
                    let base = options.get("--base")?;
                    statically_unreached(&layout, module, &decider.current, base).unwrap_or_else(
                        |error| {
                            eprintln!("Static fallback unavailable: {error}");
                            None
                        },
                    )
                });
                if unreached.as_ref().is_some_and(|u| u.contains(test)) {
                    skip.insert(test.clone());
                    "No record; reaches no change since the base".into()
                } else {
                    "No record".into()
                }
            }
        };
        reasons.insert(test.clone(), reason);
    }
    // Changes narrowed to the tests using them can still stop every context from starting:
    // one test that starts a full context runs.
    if let Some(change) = decider.startup.iter().next() {
        let most = contexts.values().map(|(c, _, _)| *c).max().unwrap_or(0);
        let full: Vec<(&String, usize, bool)> = contexts
            .iter()
            .filter(|(_, (c, _, _))| most > 0 && c * 10 >= most * 9)
            .map(|(t, (_, methods, verified))| (t, *methods, *verified))
            .collect();
        if !full
            .iter()
            .any(|(t, _, verified)| *verified || !skip.contains(*t))
        {
            if let Some((test, _, _)) = full.iter().min_by_key(|(t, methods, _)| (*methods, *t)) {
                skip.remove(*test);
                let more = decider.startup.len() - 1;
                let others = if more > 0 {
                    format!(" and {more} more")
                } else {
                    String::new()
                };
                reasons.insert(
                    (*test).clone(),
                    format!("Startup check for changes it does not use: {change}{others}"),
                );
            }
        }
    }
    fs::write(
        &out,
        skip.iter().map(|t| format!("{t}\n")).collect::<String>(),
    )?;
    // Named after the test JVM (its scratch files are `decide-<pid>-…`), so that `run` can take
    // each test's reason from the JVM that ran or dropped it.
    let name = format!("decisions-{}.json", jvm_pid(&out, "decide"));
    let reasons: BTreeMap<String, String> = reasons
        .into_iter()
        .map(|(test, reason)| (qualified(module, &test), reason))
        .collect();
    let run = run_dir(&dir, session);
    fs::create_dir_all(&run)?;
    write_json(&run.join(name), &reasons)?;
    Ok(0)
}

pub(crate) fn cache_dir() -> Result<PathBuf> {
    if let Some(dir) = env::var_os("SIEVE_CACHE_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(dir) = env::var_os("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(dir).join("sieve"));
    }
    if cfg!(windows) {
        if let Some(dir) = env::var_os("LOCALAPPDATA") {
            return Ok(PathBuf::from(dir).join("sieve"));
        }
    }
    let home = PathBuf::from(env::var_os("HOME").ok_or("Set SIEVE_CACHE_DIR or HOME")?);
    Ok(if cfg!(target_os = "macos") {
        home.join("Library/Caches/sieve")
    } else {
        home.join(".cache/sieve")
    })
}

#[cfg(feature = "agent")]
const JARS: &[(&str, &[u8])] = &[
    (
        "sieve-agent.jar",
        include_bytes!(concat!(env!("OUT_DIR"), "/sieve-agent.jar")),
    ),
    (
        "sieve-probe.jar",
        include_bytes!(concat!(env!("OUT_DIR"), "/sieve-probe.jar")),
    ),
    (
        "sieve-maven.jar",
        include_bytes!(concat!(env!("OUT_DIR"), "/sieve-maven.jar")),
    ),
];

#[cfg(not(feature = "agent"))]
const JARS: &[(&str, &[u8])] = &[];

/// Extracts the embedded agent to the user cache and returns its path. Both jars are compared
/// with the embedded bytes on every use, so a tampered or truncated copy is replaced.
pub fn agent_jar() -> Result<PathBuf> {
    if JARS.is_empty() {
        return Err("This sieve was built without the agent (--no-default-features)".into());
    }
    let mut h = bytecode::Hasher::default();
    for (_, bytes) in JARS {
        h.field(bytes);
    }
    let dir = cache_dir()?.join(format!("agent-{}", h.finish()));
    fs::create_dir_all(&dir).map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    for (name, bytes) in JARS {
        let path = dir.join(name);
        if fs::read(&path).ok().as_deref() != Some(*bytes) {
            let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
            temp.write_all(bytes)?;
            temp.persist(&path)?;
        }
    }
    Ok(dir.join(JARS[0].0))
}

/// The Maven extension that selects test classes inside the build, extracted with the agent.
pub fn maven_extension() -> Result<PathBuf> {
    Ok(agent_jar()?.with_file_name("sieve-maven.jar"))
}

/// Writes the agent options and returns the `-javaagent` option that loads the agent. It
/// reaches test JVMs through `JDK_JAVA_OPTIONS`, which every `java` launch reads whatever the
/// POM's `argLine` says; the agent ignores the build tool's own JVM.
#[allow(clippy::too_many_arguments)]
fn agent_option(
    workspace: &Path,
    dir: &Path,
    mode: &str,
    base: Option<&str>,
    context: &str,
    session: &str,
    config: &Config,
    portable: bool,
    test_methods: bool,
    evidence: bool,
) -> Result<String> {
    let jar = agent_jar()?;
    let exe = env::current_exe()?.canonicalize()?;
    let mut props = String::new();
    let outputs: Vec<String> = Layout::read(workspace)?
        .outputs()
        .iter()
        .map(|(d, _)| plain(d))
        .collect();
    let separator = if cfg!(windows) { ";" } else { ":" };
    for (key, value) in [
        ("workspace", plain(workspace)),
        ("sieve", plain(&exe)),
        ("outputs", outputs.join(separator)),
        ("mode", mode.into()),
        ("base", base.unwrap_or_default().into()),
        ("context", context.into()),
        ("session", session.into()),
        ("record_env", config.record_env.join(",")),
        (
            "ignore_properties",
            config.record_ignore_properties.join(","),
        ),
        ("portable", portable.to_string()),
        ("test_methods", test_methods.to_string()),
        ("evidence", evidence.to_string()),
    ] {
        // Properties files treat backslashes as escapes.
        props += &format!("{key}={}\n", value.replace('\\', "\\\\"));
    }
    // Printed env options remain valid after a wrapper run writes its own options.
    let file = if session.is_empty() {
        dir.join(format!(
            "env-agent-{}.properties",
            bytecode::hash(props.as_bytes())
        ))
    } else {
        dir.join("agent.properties")
    };
    fs::write(&file, props)?;
    let option = format!("-javaagent:{}={}", jar.display(), file.display());
    if option.chars().any(char::is_whitespace) {
        return Err(format!(
            "The agent path contains whitespace, which JDK_JAVA_OPTIONS splits: {option}. \
             Set SIEVE_CACHE_DIR, or move the workspace."
        )
        .into());
    }
    Ok(option)
}

/// `JDK_JAVA_OPTIONS` with the agent in front of what the environment already sets.
fn java_options(option: &str) -> String {
    match env::var("JDK_JAVA_OPTIONS") {
        Ok(existing) if !existing.trim().is_empty() => format!("{option} {existing}"),
        _ => option.to_owned(),
    }
}

fn supported(config: &Config) -> Result<()> {
    if !matches!(config.tool.as_str(), "maven" | "gradle") {
        return Err("\"records\" needs a Maven or Gradle project".into());
    }
    Ok(())
}

/// `sieve env --workspace PATH [--base REV]`: the `JDK_JAVA_OPTIONS` value that gives plain
/// `mvn test` or `mvn verify` the same selection as `sieve run`.
pub fn env_command(args: Vec<String>) -> Result<u8> {
    let options = options(args, &["--workspace", "--base"])?;
    let workspace =
        PathBuf::from(options.get("--workspace").map_or(".", String::as_str)).canonicalize()?;
    let config = match workspace.join("impact.json").is_file() {
        true => Config::read(&workspace)?,
        false => Config::local_default(&workspace).ok_or("No impact.json; run sieve init")?,
    };
    if config.tool != "maven" {
        return Err("sieve env is for plain Maven; on Gradle, use sieve run".into());
    }
    supported(&config)?;
    let dir = prepare(&workspace)?;
    let _execution = execution_guard(&dir, "")?;
    println!(
        "{}",
        // A plain Maven launch has no previously validated wrapper invocation. Its absent
        // records must run even when the caller supplies a green Git base.
        java_options(&agent_option(
            &workspace, &dir, "select", None, "", "", &config, false, false, true
        )?)
    );
    Ok(0)
}

/// Files that can affect a build, with metadata and content, relative to the workspace.
fn tree(config: &Config, workspace: &Path) -> Result<BTreeMap<String, String>> {
    let listed = Command::new("git")
        .current_dir(workspace)
        .args([
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ])
        .output();
    let mut paths = Vec::new();
    match listed {
        Ok(output) if output.status.success() => {
            for path in output.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()) {
                paths.push(String::from_utf8(path.to_vec())?);
            }
        }
        _ => {
            fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
                for entry in fs::read_dir(dir)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    if entry.file_type()?.is_dir() {
                        if !matches!(name.to_str(), Some("target" | ".git" | DIR | ".idea")) {
                            walk(root, &entry.path(), out)?;
                        }
                    } else {
                        let path = entry.path();
                        out.push(
                            path.strip_prefix(root)?
                                .to_string_lossy()
                                .replace('\\', "/"),
                        );
                    }
                }
                Ok(())
            }
            walk(workspace, workspace, &mut paths)?;
        }
    }
    let mut tree = BTreeMap::new();
    for path in paths {
        if path.starts_with(".sieve/") || config.ignored(&path, "") {
            continue;
        }
        let stamp = match fs::metadata(workspace.join(&path)) {
            Ok(meta) => {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                format!(
                    "{}:{modified}:{}",
                    meta.len(),
                    file_hash(&workspace.join(&path))
                )
            }
            Err(_) => "-".into(),
        };
        tree.insert(path, stamp);
    }
    Ok(tree)
}

/// The last `sieve run` in local mode.
#[derive(Default, Serialize, Deserialize)]
struct LastRun {
    key: String,
    passed: bool,
    /// The build output holds everything in `tree`: the run compiled it, whether or not its
    /// tests passed.
    #[serde(default)]
    compiled: bool,
    #[serde(default)]
    context: String,
    build: String,
    tree: BTreeMap<String, String>,
    /// Jars and other agents of the test JVMs.
    #[serde(default)]
    external: String,
    /// After a passing run of several modules.
    #[serde(default)]
    modules: BTreeMap<String, ModuleRun>,
}

/// Why the build must start with `clean`: output from deleted or renamed files, or from
/// build and generated inputs, may otherwise survive.
fn clean_reason(
    config: &Config,
    last: Option<&LastRun>,
    tree: &BTreeMap<String, String>,
    build: &str,
) -> Option<String> {
    let Some(last) = last else {
        return Some("No earlier local run".into());
    };
    if !last.compiled {
        // Pending state is written before Maven starts. An interrupted clean must never
        // make preserved-metadata source edits look compiled to the next run.
        return Some("Earlier local run did not compile or finish".into());
    }
    if last.build != build {
        return Some("Build input changed".into());
    }
    for (path, stamp) in &last.tree {
        if stamp != "-" && tree.get(path).is_none_or(|s| s == "-") {
            return Some(format!("Deleted or renamed: {path}"));
        }
        // Maven's incremental compiler can miss a body edit whose size and timestamp were
        // preserved. Such an edit must compile before bytecode records may decide tests.
        if let Some(now) = tree.get(path) {
            if stamp != now
                && stamp.rsplit_once(':').map(|(meta, _)| meta)
                    == now.rsplit_once(':').map(|(meta, _)| meta)
            {
                return Some(format!("Content changed with unchanged metadata: {path}"));
            }
        }
    }
    tree.iter()
        .find(|(path, stamp)| config.generated_input(path) && last.tree.get(*path) != Some(stamp))
        .map(|(path, _)| format!("Generated input changed: {path}"))
}

/// The files that records list, per module as [`record_path`] spells it.
fn recorded_files(dir: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in fs::read_dir(dir.join("records"))
        .into_iter()
        .flatten()
        .flatten()
    {
        if let Some(record) = read_json::<RecordInputs>(&entry.path()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let module = name.split_once("%3A").map_or(".", |(module, _)| module);
            files
                .entry(module.to_owned())
                .or_default()
                .extend(record.files.into_keys());
        }
    }
    files
}

/// What a module's tests depended on when they last passed, without its sources.
#[derive(Default, Serialize, Deserialize)]
struct ModuleRun {
    state: String,
    /// [`qualified`] names.
    tests: BTreeSet<String>,
}

/// Per module, a digest of the build output its tests see and of the files its records list,
/// so that an edit to one of them counts even where the tree leaves it out.
fn module_states(layout: &Layout, dir: &Path) -> Result<BTreeMap<String, String>> {
    let hashes = Hashes::new(&layout.workspace);
    let recorded = recorded_files(dir);
    let mut outputs: BTreeMap<PathBuf, String> = BTreeMap::new();
    let mut states = BTreeMap::new();
    for module in layout.config.modules.keys() {
        let mut h = bytecode::Hasher::default();
        for (dir, _, _) in layout.visible(module) {
            if !outputs.contains_key(&dir) {
                outputs.insert(dir.clone(), output_state(&dir)?);
            }
            h.field(dir.to_string_lossy().as_bytes())
                .field(outputs[&dir].as_bytes());
        }
        for file in recorded.get(&encoded(module)).into_iter().flatten() {
            h.field(file.as_bytes()).field(hashes.of(file).as_bytes());
        }
        states.insert(module.clone(), h.finish());
    }
    Ok(states)
}

/// The modules whose tests no change since the last passing run reaches, by the module graph:
/// their test JVMs need not start to find that out.
fn unreached_modules(
    layout: &Layout,
    last: &LastRun,
    changed: &BTreeSet<String>,
    states: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
    if !graph_is_current(layout)? {
        return Ok(BTreeSet::new());
    }
    let selected = layout.config.select(changed.clone(), "").modules;
    Ok(last
        .modules
        .iter()
        .filter(|(module, run)| {
            !selected.contains(*module) && states.get(*module) == Some(&run.state)
        })
        .map(|(module, _)| module.clone())
        .collect())
}

/// Whether `impact.json` describes the build as it is now.
fn graph_is_current(layout: &Layout) -> Result<bool> {
    let Layout { workspace, config } = layout;
    let graph = fingerprint::build_inputs_with_logic(workspace, &config.build_logic)?;
    Ok(config.build_fingerprint.as_ref() == Some(&graph))
}

/// What a passing `--ci --full` run of several modules tested, for checkouts that restore its
/// records but not its build output. Removed when a later run could contradict it.
#[derive(Serialize, Deserialize)]
struct Shared {
    context: String,
    build: String,
    /// Content hash per path: other checkouts have other modification times.
    tree: BTreeMap<String, String>,
    /// [`qualified`] test names per module.
    modules: BTreeMap<String, BTreeSet<String>>,
}

const SHARED: &str = "shared.json";

/// The content part of [`tree`]'s stamps.
fn contents(tree: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    tree.iter()
        .map(|(path, stamp)| {
            let content = stamp.splitn(3, ':').nth(2).unwrap_or("-");
            (path.clone(), content.to_owned())
        })
        .collect()
}

/// The modules, with their tests, that no change since the shared run reaches by the module
/// graph, as in module-level selection. Files that records list count even where the tree
/// leaves them out; build output does not exist yet and follows from the compared inputs.
fn unreached_since_shared(
    layout: &Layout,
    dir: &Path,
    shared: Shared,
    tree: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    if !graph_is_current(layout)? {
        return Ok(BTreeMap::new());
    }
    let now = contents(tree);
    let changed = now
        .iter()
        .filter(|(path, content)| shared.tree.get(*path) != Some(content))
        .map(|(path, _)| path.clone())
        .chain(
            shared
                .tree
                .keys()
                .filter(|p| !now.contains_key(*p))
                .cloned(),
        )
        .collect();
    let mut selected = layout.config.select(changed, "").modules;
    let built: Vec<PathBuf> = layout
        .config
        .modules
        .keys()
        .flat_map(|module| ["target", "build"].map(|name| layout.dir(module).join(name)))
        .collect();
    let hashes = Hashes::new(&layout.workspace);
    for entry in fs::read_dir(dir.join("records"))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let module = name.split_once("%3A").map_or(".", |(module, _)| module);
        let unchanged = read_json::<RecordInputs>(&entry.path()).is_some_and(|record| {
            record.passed
                && record.files.iter().all(|(key, hash)| {
                    let path = key
                        .strip_prefix(LISTED)
                        .or_else(|| key.strip_prefix(JAR))
                        .unwrap_or(key);
                    let path = layout.workspace.join(path);
                    built.iter().any(|dir| path.starts_with(dir)) || hashes.of(key) == *hash
                })
        });
        if !unchanged {
            let module = layout.config.modules.keys().find(|m| encoded(m) == module);
            selected.extend(module.cloned());
        }
    }
    Ok(shared
        .modules
        .into_iter()
        .filter(|(module, _)| !selected.contains(module))
        .collect())
}

/// Marks the records of test classes that failed in the build reports, and after a failed
/// build, of those that ran without the agent reporting them, as failed. Returns them.
fn mark_failures(
    config: &Config,
    dir: &Path,
    workspace: &Path,
    reported: &BTreeSet<String>,
    success: bool,
) -> Result<BTreeSet<String>> {
    let reports = match crate::reports::read_reports(workspace, &config.tool) {
        Ok(reports) => reports,
        Err(error) if success => return Err(error),
        Err(_) => Default::default(),
    };
    let class = |id: &String| reported_class(config, id);
    let mut failed: BTreeSet<String> = reports.failed.iter().map(class).collect();
    if !success {
        failed.extend(
            reports
                .executed
                .iter()
                .map(class)
                .filter(|c| !reported.contains(c)),
        );
    }
    if failed.is_empty() {
        return Ok(failed);
    }
    let _lock = Lock::acquire(dir, "lock")?;
    for test in &failed {
        let (module, class) = test.rsplit_once(':').unwrap_or((".", test));
        let path = record_path(dir, module, class);
        if let Some(mut record) = read_json::<Record>(&path) {
            record.passed = false;
            write_json(&path, &record)?;
        }
    }
    Ok(failed)
}

/// A path as the JVM spells it: without Windows' verbatim `\\?\` prefix.
fn plain(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or(text)
}

/// Maven options that take the next argument as their value.
const VALUED: &[&str] = &[
    "-P", "-pl", "-f", "-s", "-gs", "-t", "-T", "-rf", "-b", "-l", "-D",
];

/// Gradle options that take the next argument as their value.
const GRADLE_VALUED: &[&str] = &[
    "--tests",
    "-x",
    "--exclude-task",
    "-p",
    "--project-dir",
    "-I",
    "--init-script",
    "-c",
    "--settings-file",
    "-g",
    "--gradle-user-home",
    "--console",
    "--max-workers",
    "--warning-mode",
    "-D",
    "-P",
];

/// Whether the build arguments name goals, phases, or tasks, which then replace the default.
fn has_goals(tool: &str, extra: &[String]) -> bool {
    let valued = if tool == "gradle" {
        GRADLE_VALUED
    } else {
        VALUED
    };
    let mut args = extra.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            return true;
        }
        if valued.contains(&arg.as_str()) {
            args.next();
        }
    }
    false
}

/// Tests requested by name always run: Surefire's `-Dtest`, Failsafe's `-Dit.test`, Gradle's
/// `--tests`.
pub(crate) fn explicit_tests(extra: &[String]) -> bool {
    extra.iter().any(|a| {
        a.starts_with("-Dtest=")
            || a.starts_with("-Dit.test=")
            || a == "--tests"
            || a.starts_with("--tests=")
    })
}

/// The init script that attaches the agent to Gradle's `Test` tasks, extracted next to the agent
/// so that its path, and with it Gradle's caches, stay stable between runs.
pub(crate) fn gradle_init_script(jar: &Path) -> Result<PathBuf> {
    let bytes = crate::setup::GRADLE_SCRIPT;
    let path = jar.parent().ok_or("No agent directory")?.join(format!(
        "sieve-{}.init.gradle",
        &bytecode::hash(bytes)[..16]
    ));
    if fs::read(&path).ok().as_deref() != Some(bytes) {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("No directory")?)?;
        temp.write_all(bytes)?;
        temp.persist(&path)?;
    }
    Ok(path)
}

/// The test JVM's process id in a scratch file name such as `decide-<pid>-<random>.tmp`.
fn jvm_pid(path: &Path, prefix: &str) -> String {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(prefix)?.strip_prefix('-')?.split('-').next())
        .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
        .map_or_else(|| std::process::id().to_string(), str::to_owned)
}

/// Adds what the test JVMs decided and ran to the selection, and the tests of modules whose
/// JVMs did not start.
fn summarize(dir: &Path, selection: &mut Selection, quiet: BTreeSet<String>) -> Result<bool> {
    let mut ran = BTreeSet::new();
    for test in &quiet {
        let reason = "No change since the last passing run reaches the module".into();
        selection.reasons.insert(test.clone(), reason);
    }
    let mut dropped = quiet;
    let mut decided = false;
    let mut reliable = true;
    let mut notes = Vec::new();
    // Each test JVM decides about every test class, but only the classes it discovered count:
    // Surefire and Failsafe, or two Gradle `Test` tasks, see the others under another context.
    let mut decisions: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut handled: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in fs::read_dir(dir.join("run"))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if let Some(pid) = name
            .strip_prefix("decisions-")
            .and_then(|n| n.strip_suffix(".json"))
        {
            if let Some(reasons) = read_json::<BTreeMap<String, String>>(&path) {
                decided = true;
                decisions.insert(pid.to_owned(), reasons);
            }
        } else if name.starts_with("summary-") {
            if let Some(summary) = read_json::<Summary>(&path) {
                reliable &= summary.reliable;
                let jvm = handled.entry(jvm_pid(&path, "summary")).or_default();
                jvm.extend(summary.ran.iter().chain(&summary.dropped).cloned());
                ran.extend(summary.ran);
                dropped.extend(summary.dropped);
                selection.skipped_methods.extend(summary.dropped_methods);
                notes.extend(summary.notes);
            }
        }
    }
    for (pid, reasons) in &decisions {
        let own = handled.get(pid);
        for (test, reason) in reasons {
            if own.is_some_and(|own| own.contains(test)) {
                selection.reasons.insert(test.clone(), reason.clone());
            }
        }
    }
    // Classes no JVM discovered, such as abstract fixtures, keep any JVM's reason.
    for reasons in decisions.values() {
        for (test, reason) in reasons {
            selection
                .reasons
                .entry(test.clone())
                .or_insert_with(|| reason.clone());
        }
    }
    dropped.retain(|t| !ran.contains(t));
    if selection.skipped_methods.iter().any(|id| {
        id.split_once('#')
            .is_none_or(|(class, _)| !ran.contains(class))
    }) {
        notes.push("Method exclusions without class execution".into());
        reliable = false;
    }
    for test in &dropped {
        selection
            .reasons
            .entry(test.clone())
            .or_insert_with(|| "Unchanged test record".into());
    }
    selection.mode = match (
        ran.is_empty(),
        dropped.is_empty() && selection.skipped_methods.is_empty(),
    ) {
        // Nothing ran and nothing was dropped: the build stopped before the tests, or has none.
        (true, true) if !decided => "NONE",
        (_, true) => "ALL",
        (true, false) => "NONE",
        (false, false) => "SUBSET",
    };
    if !decided && !ran.is_empty() && notes.is_empty() {
        notes.push("No record selection decision was reported by the test JVM; check .sieve/agent.log and the build output (requires Java 17+ and JUnit or TestNG)".into());
    }
    if !notes.is_empty() {
        selection.reason = format!("{}; {}", selection.reason, notes.join("; "));
    }
    selection.tests = ran;
    selection.skipped = dropped;
    Ok(reliable)
}

/// Local speed-ups, each switched with `--with`/`--without NAME`.
#[derive(Debug, Default)]
pub struct Levers {
    pub on: BTreeSet<String>,
    pub off: BTreeSet<String>,
}

/// Every speed-up changes native build behavior and must be requested explicitly, except
/// `jgitver` on Maven builds that load it (see `Levers::with_defaults`).
pub const LEVERS: &[&str] = &[
    "reuse",
    "jgitver",
    "mvnd",
    "repackage",
    "kotlin-incremental",
    "test-methods",
];

/// Whether the Maven build loads the jgitver extension.
fn uses_jgitver(workspace: &Path) -> bool {
    fs::read_to_string(workspace.join(".mvn/extensions.xml"))
        .is_ok_and(|extensions| extensions.contains("jgitver"))
}

impl Levers {
    pub fn validate(&self) -> Result<()> {
        match self
            .on
            .iter()
            .chain(&self.off)
            .find(|l| !LEVERS.contains(&l.as_str()))
        {
            Some(lever) => {
                Err(format!("Unknown speed-up {lever:?}; known: {}", LEVERS.join(", ")).into())
            }
            None => Ok(()),
        }
    }

    fn enabled(&self, name: &str) -> bool {
        !self.off.contains(name) && self.on.contains(name)
    }

    /// Records need the `jgitver` speed-up: jgitver stamps the commit into the project version
    /// and the test JVM's properties, which would invalidate every record that reads them on
    /// each commit. Tests do not depend on the version, so a Maven build that loads jgitver
    /// skips it unless `--without jgitver` keeps it. Defaulted levers equal explicit ones, so
    /// records stay valid when `--with jgitver` is added or dropped.
    pub fn with_defaults(mut self, workspace: &Path, gradle: bool) -> Self {
        if !gradle && !self.off.contains("jgitver") && uses_jgitver(workspace) {
            self.on.insert("jgitver".into());
        }
        self
    }

    /// Switches the levers on for `command`, returning each lever's state for `--output`.
    fn apply(
        &self,
        workspace: &Path,
        executable: &mut String,
        explicit: bool,
        command: &mut Command,
        args: &mut Vec<String>,
    ) -> BTreeMap<String, String> {
        let mut states = BTreeMap::new();
        let reuse = if !self.enabled("reuse") {
            "off".to_owned()
        } else if env::var_os("TESTCONTAINERS_REUSE_ENABLE").is_some() {
            "as set in the environment".to_owned()
        } else {
            // Effective for containers that opt in with `withReuse(true)`.
            command.env("TESTCONTAINERS_REUSE_ENABLE", "true");
            "on".to_owned()
        };
        states.insert("reuse".into(), reuse);
        states.insert(
            "test-methods".into(),
            if self.enabled("test-methods") {
                "on"
            } else {
                "off"
            }
            .into(),
        );
        let jgitver = if !uses_jgitver(workspace) {
            "not used".to_owned()
        } else if self.enabled("jgitver") {
            // Filtered resources that embed the version change and rerun their readers.
            args.push("-Djgitver.skip=true".into());
            "on".to_owned()
        } else {
            "off".to_owned()
        };
        states.insert("jgitver".into(), jgitver);
        for (lever, arg) in [
            ("repackage", "-Dspring-boot.repackage.skip=true"),
            ("kotlin-incremental", "-Dkotlin.compiler.incremental=true"),
        ] {
            let state = if self.enabled(lever) {
                args.push(arg.into());
                "on"
            } else {
                "off"
            };
            states.insert(lever.into(), state.into());
        }
        let mvnd = if !self.enabled("mvnd") {
            "off".to_owned()
        } else if explicit {
            "off: --executable given".to_owned()
        } else if Command::new("mvnd")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
        {
            *executable = "mvnd".into();
            "on".to_owned()
        } else {
            "not installed".to_owned()
        };
        states.insert("mvnd".into(), mvnd);
        states
    }
}

/// Options of `sieve run` in local mode.
pub struct Run {
    pub base: Option<String>,
    pub full: bool,
    pub output: Option<PathBuf>,
    pub executable: Option<String>,
    pub levers: Levers,
    pub extra: Vec<String>,
    /// Records that hold on other machines and checkouts: no absolute paths, tool locations,
    /// or host identity in the invocation and test-JVM context.
    pub ci: bool,
}

/// Environment variables whose values are tool locations, which `--ci` leaves out.
const LOCATIONS: &[&str] = &["JAVA_HOME", "PATH"];

fn invocation(
    config: &Config,
    executable: &str,
    extra: &[String],
    levers: &Levers,
    portable: bool,
) -> Result<String> {
    let mut h = bytecode::Hasher::default();
    // New probes must not trust records gathered by an older agent.
    for (_, bytes) in JARS {
        h.field(bytes);
    }
    let tool = match portable {
        // The same wrapper or build tool, wherever it is installed.
        true => Path::new(executable)
            .file_name()
            .map_or_else(|| executable.into(), |n| n.to_string_lossy()),
        false => executable.into(),
    };
    h.field(portable.to_string().as_bytes())
        .field(tool.as_bytes())
        .field(&serde_json::to_vec(extra)?)
        .field(format!("{levers:?}").as_bytes());
    let mut names: BTreeSet<&str> = [
        "JAVA_HOME",
        "JDK_JAVA_OPTIONS",
        "JAVA_TOOL_OPTIONS",
        "MAVEN_ARGS",
        "MAVEN_OPTS",
        "GRADLE_OPTS",
        "TESTCONTAINERS_REUSE_ENABLE",
        "PATH",
    ]
    .into_iter()
    .collect();
    names.extend(config.record_env.iter().map(String::as_str));
    if portable {
        names.retain(|name| !LOCATIONS.contains(name));
    }
    for name in names {
        h.field(name.as_bytes())
            .field(&serde_json::to_vec(&env::var(name).ok())?);
    }
    let java_home = env::var_os("JAVA_HOME").map(PathBuf::from).or_else(|| {
        env::var_os("PATH").and_then(|path| {
            env::split_paths(&path).find_map(|dir| {
                let java = dir
                    .join(if cfg!(windows) { "java.exe" } else { "java" })
                    .canonicalize()
                    .ok()?;
                Some(java.parent()?.parent()?.to_owned())
            })
        })
    });
    if let Some(home) = java_home {
        h.field(file_hash(&home.join("release")).as_bytes());
    }
    Ok(h.finish())
}

/// Digest of every file below an output directory.
fn output_state(dir: &Path) -> Result<String> {
    fn collect(dir: &Path, files: &mut BTreeMap<PathBuf, String>) -> Result<()> {
        if !dir.is_dir() {
            return Ok(());
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                collect(&entry.path(), files)?;
            } else {
                files.insert(entry.path(), file_hash(&entry.path()));
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    collect(dir, &mut files)?;
    Ok(bytecode::hash(&serde_json::to_vec(&files)?))
}

/// The tree to compare the next one with, and whether the build output holds it. A failed
/// Maven build leaves later modules as an earlier run built them, or as unknown.
fn compiled_tree(
    config: &Config,
    last: Option<&LastRun>,
    tree: BTreeMap<String, String>,
    success: bool,
    tested: &BTreeSet<String>,
) -> (BTreeMap<String, String>, bool) {
    let behind = |path: &str| match config.module_of(path) {
        Some(module) => !tested.contains(module),
        None => true,
    };
    if success || !tested.is_empty() && config.modules.keys().all(|m| tested.contains(m)) {
        return (tree, true);
    }
    let Some(last) = last.filter(|l| l.compiled && !tested.is_empty()) else {
        return (tree, false);
    };
    let mut kept: BTreeMap<String, String> =
        tree.into_iter().filter(|(path, _)| !behind(path)).collect();
    let old = last.tree.iter().filter(|(path, _)| behind(path));
    kept.extend(old.map(|(p, s)| (p.clone(), s.clone())));
    (kept, true)
}

/// `sieve run` in local mode: one incremental Maven build with the agent.
pub fn run(config: &Config, workspace: &Path, run: Run) -> Result<u8> {
    let Run {
        base,
        full,
        output,
        executable,
        levers,
        extra,
        ci,
    } = run;
    let started = std::time::Instant::now();
    let explicit_executable = executable.is_some();
    let mut executable =
        executable.unwrap_or_else(|| crate::setup::default_executable(workspace, &config.tool));
    supported(config)?;
    let gradle = config.tool == "gradle";
    if gradle {
        if let Some(lever) = levers
            .on
            .iter()
            .find(|l| *l != "reuse" && *l != "test-methods")
        {
            return Err(format!("The {lever} speed-up is for Maven only").into());
        }
    }
    let levers = levers.with_defaults(workspace, gradle);
    if ci && levers.enabled("test-methods") {
        return Err("The test-methods speed-up requires local records, not --ci".into());
    }
    if levers.enabled("kotlin-incremental")
        && extra.iter().any(|arg| {
            arg.trim_start_matches("-D").split('=').next() == Some("kotlin.compiler.incremental")
        })
    {
        return Err(
            "Set kotlin.compiler.incremental only once: use the speed-up or the Maven property"
                .into(),
        );
    }
    let dir = prepare(workspace)?;
    let _execution = Lock::acquire(&dir, "execution.lock")?;
    let session = format!(
        "{}:{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos()
    );
    // Some native file locks also prohibit non-owner reads. Keep the token outside the lock.
    fs::write(dir.join("session"), &session)?;
    let write = |selection: &Selection| -> Result<()> {
        let json = serde_json::to_string_pretty(selection)? + "\n";
        if let Some(path) = &output {
            fs::write(path, &json)?;
        }
        eprintln!("{json}");
        Ok(())
    };
    let explicit = explicit_tests(&extra);
    let goals = has_goals(&config.tool, &extra);
    let tree = tree(config, workspace)?;
    let mut build = build_inputs(workspace)?;
    // Switching compiler modes must clean before the next record decision.
    if levers.enabled("kotlin-incremental") {
        build.push_str(":kotlin-incremental");
    }
    let context = invocation(config, &executable, &extra, &levers, ci)?;
    let mut key = bytecode::Hasher::default();
    key.field(&serde_json::to_vec(&tree)?)
        .field(build.as_bytes())
        .field(executable.as_bytes())
        .field(&serde_json::to_vec(&extra)?)
        .field(base.as_deref().unwrap_or_default().as_bytes())
        .field(context.as_bytes())
        .field(env!("CARGO_PKG_VERSION").as_bytes());
    // The files that records list, as they are now; stored with what this run recorded.
    let layout = Layout::read(workspace)?;
    let external = || -> Result<String> {
        let mut h = bytecode::Hasher::default();
        h.field(Jars::open(&dir).state().as_bytes())
            .field(agent_inputs(&dir)?.as_bytes());
        Ok(h.finish())
    };
    let keyed = |key: &bytecode::Hasher, states: &BTreeMap<String, String>| -> Result<String> {
        let mut key = key.clone();
        key.field(external()?.as_bytes());
        // IDE and plain Maven builds can change bytecode without changing workspace sources.
        for state in states.values() {
            key.field(state.as_bytes());
        }
        Ok(key.finish())
    };
    let base_key = key;
    let states = module_states(&layout, &dir)?;
    let key = keyed(&base_key, &states)?;
    let state = dir.join("last-run.json");
    let last: Option<LastRun> = read_json(&state);
    let mut selection = config.all("Test records decide inside the test JVM");
    selection.mode = "RECORDS";
    if !full
        && !explicit
        && !goals
        && config.must_run.is_empty()
        && last.as_ref().is_some_and(|l| l.passed && l.key == key)
    {
        selection.mode = "NONE";
        selection.reason = "No changes since the last passing run; no build started".into();
        summarize_run(
            &dir,
            workspace,
            config,
            false,
            &BTreeSet::new(),
            None,
            started,
            &mut selection,
        );
        write(&selection)?;
        print_summary(&selection, config.modules.len());
        return Ok(0);
    }
    // Gradle's incremental compilation removes the output of deleted sources itself.
    let clean = match gradle {
        true => None,
        false => clean_reason(config, last.as_ref(), &tree, &build),
    };
    // Paths added, edited, or removed since the last run, for `--output`.
    if let Some(last) = &last {
        selection.changed = tree
            .iter()
            .filter(|(path, stamp)| last.tree.get(*path) != Some(stamp))
            .map(|(path, _)| path.clone())
            .chain(last.tree.keys().filter(|p| !tree.contains_key(*p)).cloned())
            .collect();
    }
    // Until this run finishes, the next one cleans after anything either tree saw deleted.
    let mut seen = last.as_ref().map(|l| l.tree.clone()).unwrap_or_default();
    seen.extend(tree.clone());
    write_json(
        &state,
        &LastRun {
            context: context.clone(),
            build: last.as_ref().map_or_else(String::new, |l| l.build.clone()),
            tree: seen,
            ..LastRun::default()
        },
    )?;
    // A Gradle test JVM cannot see `--tests`, so named tests switch selection off here.
    let mode = if full || (gradle && explicit) {
        "record"
    } else {
        "select"
    };
    // The base can substitute for missing records only under an invocation already shown
    // green. Git alone says nothing about changed -D properties or environment inputs.
    let fallback_base = base.as_deref().filter(|_| {
        last.as_ref()
            .is_some_and(|l| l.passed && l.context == context)
    });
    // The extension that keeps a Maven module's tests from starting may be in use already.
    let skippable = gradle || !crate::setup::own_maven_extensions(workspace, &extra);
    // Only full `--ci` runs refresh the shared records; the others would record for nobody.
    let evidence = !ci || full;
    let shared = dir.join(SHARED);
    let restored = match read_json::<Shared>(&shared) {
        Some(run)
            if !evidence
                && run.context == context
                && run.build == build
                && !explicit
                && config.must_run.is_empty()
                && skippable =>
        {
            unreached_since_shared(&layout, &dir, run, &tree)?
        }
        _ => BTreeMap::new(),
    };
    let quiet = match &last {
        _ if !evidence => restored.keys().cloned().collect(),
        Some(last)
            if last.passed
                && last.context == context
                && last.build == build
                && last.external == external()?
                && mode == "select"
                && !explicit
                && clean.is_none()
                && config.must_run.is_empty()
                && skippable =>
        {
            unreached_modules(&layout, last, &selection.changed, &states)?
        }
        _ => BTreeSet::new(),
    };
    let option = agent_option(
        workspace,
        &dir,
        mode,
        fallback_base,
        &context,
        &session,
        config,
        ci,
        levers.enabled("test-methods"),
        evidence,
    )?;
    let run_dir = dir.join("run");
    fs::remove_dir_all(&run_dir)?;
    fs::create_dir_all(&run_dir)?;
    let mut args: Vec<String> = if gradle {
        // The daemon stays: it is what keeps a warm Gradle fast. The agent reaches only the
        // `Test` tasks' JVMs, through the init script, never the daemons.
        let script = gradle_init_script(&agent_jar()?)?;
        vec![
            "--console=plain".into(),
            "--init-script".into(),
            plain(&script),
            format!("-Pimpact.agent={option}"),
        ]
    } else {
        vec!["-B".into(), "-ntp".into()]
    };
    if clean.is_some() {
        args.push("clean".into());
    }
    if !goals {
        // Gradle's `--tests` filters the task named before it, which must be a `Test` task.
        let task = if explicit { "test" } else { "impactTests" };
        args.push(if gradle { task } else { "verify" }.into());
    }
    let mut command = Command::new("");
    selection.speedups = levers.apply(
        workspace,
        &mut executable,
        explicit_executable,
        &mut command,
        &mut args,
    );
    if !quiet.is_empty() {
        if gradle {
            let modules = config.modules.keys().filter(|m| !quiet.contains(*m));
            let modules: Vec<&str> = modules.map(String::as_str).collect();
            args.push(format!("-Pimpact.modules={}", modules.join(",")));
        } else {
            let list = run_dir.join("skip.txt");
            let dirs = quiet.iter().map(|m| plain(&layout.dir(m)) + "\n");
            fs::write(&list, dirs.collect::<String>())?;
            args.push(format!(
                "-Dmaven.ext.class.path={}",
                plain(&maven_extension()?)
            ));
            args.push(format!("-Dsieve.skip={}", plain(&list)));
        }
    }
    args.extend(extra);
    // Reports of dropped tests would otherwise survive from earlier runs.
    crate::timing::clear_reports(workspace, &config.tool)?;
    selection.reason = match &clean {
        Some(reason) => format!("{}; clean: {reason}", selection.reason),
        None if gradle => format!("{}; incremental build, Gradle daemon", selection.reason),
        None => format!("{}; incremental build", selection.reason),
    };
    eprintln!("{}", serde_json::to_string_pretty(&selection)?);
    let mut build_tool = Command::new(&executable);
    build_tool.envs(command.get_envs().filter_map(|(k, v)| Some((k, v?))));
    if !gradle {
        build_tool.env("JDK_JAVA_OPTIONS", java_options(&option));
    }
    let status = build_tool.current_dir(workspace).args(&args).status()?;
    let last_tests = last.as_ref().map(|l| &l.modules);
    let quiet_tests: BTreeSet<String> = quiet
        .iter()
        .filter_map(|module| last_tests?.get(module))
        .flat_map(|run| run.tests.iter().cloned())
        .chain(restored.into_values().flatten())
        .collect();
    let mut reliable = summarize(&dir, &mut selection, quiet_tests)?;
    let now = module_states(&layout, &dir)?;
    if !quiet.is_empty() {
        selection.reason = format!(
            "{}; no test JVM for {} of {} modules, which no change reaches",
            selection.reason,
            quiet.len(),
            config.modules.len()
        );
        // The build itself changed what their tests see: the next run asks their records.
        // A checkout with nothing but records had no output to compare.
        let mut quiet = quiet.iter().filter(|_| evidence);
        if let Some(module) = quiet.find(|m| now.get(*m) != states.get(*m)) {
            reliable = false;
            selection.reason = format!(
                "{}; the output of {module} changed without a source change",
                selection.reason
            );
        }
    }
    if !evidence {
        selection.reason = format!("{}; records left as restored", selection.reason);
    } else if !reliable {
        selection.reason = format!(
            "{}; incomplete runtime evidence; no-build shortcut disabled",
            selection.reason
        );
    }
    if !status.success() && selection.tests.is_empty() && selection.skipped.is_empty() {
        selection.reason = format!("{}; the build failed before any test ran", selection.reason);
    }
    // Failures the agent could not record, such as a crashed fork or an ignored test failure.
    let failed = mark_failures(config, &dir, workspace, &selection.tests, status.success())?;
    if !failed.is_empty() {
        selection.reason = format!("{}; failed: {}", selection.reason, failed.len());
    }
    let native = match crate::reports::read_reports(workspace, &config.tool) {
        Ok(reports) => reports,
        Err(_) if !status.success() => Default::default(),
        Err(error) => return Err(error),
    };
    let unobserved: BTreeSet<String> = native
        .executed
        .iter()
        .map(|id| reported_class(config, id))
        .filter(|name| !selection.tests.contains(name))
        .collect();
    let observed = unobserved.is_empty();
    if !observed {
        selection.reason = format!(
            "{}; {} test classes ran without Sieve execution-listener events; record selection is inactive for them (requires Java 17+ and JUnit or TestNG); no-build shortcut disabled",
            selection.reason,
            unobserved.len()
        );
        selection.tests.extend(unobserved);
        selection.mode = if selection.skipped.is_empty() && selection.skipped_methods.is_empty() {
            "ALL"
        } else {
            "SUBSET"
        };
    }
    // Failed builds and custom tasks may stop before every test JVM discovers its classes.
    let suite: BTreeSet<String> = selection
        .tests
        .iter()
        .chain(&selection.skipped)
        .cloned()
        .collect();
    let skipped = selection.skipped.clone();
    summarize_run(
        &dir,
        workspace,
        config,
        true,
        &skipped,
        (!explicit
            && !goals
            && status.success()
            && failed.is_empty()
            && observed
            && !suite.is_empty())
        .then_some(&suite),
        started,
        &mut selection,
    );
    write(&selection)?;
    print_summary(&selection, config.modules.len());
    let passed = status.success() && failed.is_empty() && observed && reliable;
    let mut modules: BTreeMap<String, ModuleRun> = BTreeMap::new();
    let mut tested = BTreeSet::new();
    for test in selection.tests.iter().chain(&selection.skipped) {
        let module = test.rsplit_once(':').map_or(".", |(module, _)| module);
        tested.insert(module.to_owned());
        let run = modules.entry(module.to_owned()).or_default();
        run.tests.insert(test.clone());
    }
    for (module, state) in &now {
        modules.entry(module.clone()).or_default().state = state.clone();
    }
    // Test failures come after compilation; other failures may come before.
    if !status.success() && failed.is_empty() {
        tested.clear();
    }
    let refreshed = passed && ci && full && config.modules.len() > 1;
    if refreshed {
        write_json(
            &shared,
            &Shared {
                context: context.clone(),
                build: build.clone(),
                tree: contents(&tree),
                modules: modules
                    .iter()
                    .map(|(module, run)| (module.clone(), run.tests.clone()))
                    .collect(),
            },
        )?;
    } else if (evidence || !status.success() || !failed.is_empty()) && shared.is_file() {
        fs::remove_file(&shared)?;
    }
    let (tree, compiled) = compiled_tree(config, last.as_ref(), tree, status.success(), &tested);
    // Later modules still hold the output of the build inputs they were built with.
    let build = match &last {
        Some(last) if !status.success() && !config.modules.keys().all(|m| tested.contains(m)) => {
            last.build.clone()
        }
        _ => build,
    };
    write_json(
        &state,
        &LastRun {
            key: keyed(&base_key, &now)?,
            passed,
            compiled,
            context,
            build,
            tree,
            external: external()?,
            modules: match passed && config.modules.len() > 1 {
                true => modules,
                false => BTreeMap::new(),
            },
        },
    )?;
    // The exit status stays Maven's, which ignored failures leave at success.
    Ok(if status.success() { 0 } else { 1 })
}

/// Adds the run summary to the selection.
#[allow(clippy::too_many_arguments)]
fn summarize_run(
    dir: &Path,
    workspace: &Path,
    config: &Config,
    built: bool,
    skipped: &BTreeSet<String>,
    suite: Option<&BTreeSet<String>>,
    started: std::time::Instant,
    selection: &mut Selection,
) {
    let test_dirs = crate::summary::test_dirs(
        workspace,
        &config.modules.keys().cloned().collect(),
        &config.tool,
    );
    // A partial class must not replace its full-suite timing or case count.
    match crate::summary::finish(
        selection.skipped_methods.is_empty(),
        dir,
        workspace,
        &config.tool,
        config.modules.keys().ne(["."]),
        built,
        skipped,
        suite,
        &test_dirs,
        started.elapsed().as_secs_f64(),
    ) {
        Ok(mut summary) => {
            summary.cases_total += selection.skipped_methods.len();
            selection.summary = Some(summary);
        }
        // The summary is informational: a problem with it never fails the run.
        Err(error) => eprintln!("sieve: no summary: {error}"),
    }
}

/// Prints the summary last, below the build output and the selection.
fn print_summary(selection: &Selection, modules: usize) {
    if let Some(summary) = &selection.summary {
        for line in summary.lines() {
            eprintln!("{line}");
        }
        summary.publish(selection, modules);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip file of central directory entries alone, which is all `jar_entries` reads.
    fn zip(entries: &[(&str, u32)]) -> Vec<u8> {
        let mut directory = Vec::new();
        for (name, crc) in entries {
            let mut entry = [0u8; 46];
            entry[..4].copy_from_slice(b"PK\x01\x02");
            entry[16..20].copy_from_slice(&crc.to_le_bytes());
            entry[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
            directory.extend(entry);
            directory.extend(name.as_bytes());
        }
        let mut end = [0u8; 22];
        end[..4].copy_from_slice(b"PK\x05\x06");
        end[10..12].copy_from_slice(&(entries.len() as u16).to_le_bytes());
        end[12..16].copy_from_slice(&(directory.len() as u32).to_le_bytes());
        [b"launch script".to_vec(), directory, end.to_vec()].concat()
    }

    #[test]
    fn packaged_jars_count_without_project_classes_and_build_stamps() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(
            root.join("impact.json"),
            r#"{"tool":"maven","modules":{"a":[]}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("a/target/classes/x")).unwrap();
        fs::write(root.join("a/target/classes/x/Own.class"), "").unwrap();
        let jar = root.join("a/target/a.jar");
        let state = |entries: &[(&str, u32)]| {
            fs::write(&jar, zip(entries)).unwrap();
            recorded_hash(root, "jar:a/target/a.jar")
        };
        let base = state(&[("x/Own.class", 1), ("rates.txt", 2)]);
        let stamp = "META-INF/maven/g/a/pom.properties";
        assert_eq!(
            base,
            state(&[("x/Own.class", 9), (stamp, 3), ("rates.txt", 2)])
        );
        assert_ne!(base, state(&[("x/Own.class", 1), ("rates.txt", 3)]));
        assert_ne!(base, state(&[("x/Own.class", 1)]));
        // A class the build put there from elsewhere, such as a shaded library.
        let shaded = [("x/Own.class", 1), ("rates.txt", 2), ("y/Shaded.class", 4)];
        assert_ne!(base, state(&shaded));
        fs::remove_file(&jar).unwrap();
        assert_eq!(recorded_hash(root, "jar:a/target/a.jar"), "-");
        assert_eq!(jar_entries(b"no zip file, but long enough"), None);
    }

    #[test]
    fn gradles_worker_jar_counts_by_its_entries() {
        let [one, other] = [
            zip(&[("a/A.class", 1), ("b/B.class", 2)]),
            zip(&[("b/B.class", 2), ("a/A.class", 1)]),
        ];
        let worker =
            |bytes: &[u8]| jar_hash("/home/caches/8.13/workerMain/gradle-worker.jar", bytes);
        assert_eq!(worker(&one), worker(&other));
        assert_ne!(
            worker(&one),
            worker(&zip(&[("a/A.class", 1), ("b/B.class", 3)]))
        );
        assert_ne!(worker(&one), worker(&zip(&[("a/A.class", 1)])));
        assert_ne!(
            worker(b"not a zip file, one"),
            worker(b"not a zip file, two")
        );
        // The order of a library's entries can matter, so its bytes count.
        assert_ne!(
            jar_hash("/r/lib-1.0.jar", &one),
            jar_hash("/r/lib-1.0.jar", &other)
        );
    }

    #[test]
    fn modules_see_their_dependencies_and_shared_tests_only() {
        let temp = tempfile::tempdir().unwrap();
        let root = &temp.path().canonicalize().unwrap();
        for module in ["app", "lib", "base", "other"] {
            fs::create_dir_all(root.join(module)).unwrap();
        }
        fs::write(
            root.join("impact.json"),
            r#"{"tool":"maven","shared_tests":["base"],
                "modules":{"app":["lib"],"lib":["base"],"base":[],"other":["lib"]}}"#,
        )
        .unwrap();
        let layout = Layout::read(root).unwrap();
        let seen: Vec<String> = layout
            .visible("app")
            .into_iter()
            .map(|(dir, _, _)| dir.strip_prefix(root).unwrap().display().to_string())
            .collect();
        assert_eq!(
            seen,
            [
                "app/target/classes",
                "app/target/test-classes",
                "base/target/classes",
                "base/target/test-classes",
                "lib/target/classes"
            ]
        );
        let dir = |name: &str| root.join(name).display().to_string();
        assert_eq!(layout.module(Some(&dir("lib"))).unwrap(), "lib");
        assert!(layout.module(Some(&dir("."))).is_err());
        assert!(layout.module(None).is_err());
        let name = |module| {
            record_path(root, module, "x.T")
                .file_name()
                .unwrap()
                .to_owned()
        };
        assert_eq!(name("."), "x.T.json");
        assert_ne!(name("a/b"), name("a%2Fb"));
        assert_eq!(reported_class(&layout.config, "a/b:unit:x.T$N"), "a/b:x.T");
    }

    #[test]
    fn external_agent_replacement_changes_the_no_build_key() {
        let temp = tempfile::tempdir().unwrap();
        let agent = temp.path().join("other agent.jar");
        fs::write(&agent, "original").unwrap();
        let paths = external_agents(
            &[
                "-javaagent:other agent.jar=output=somewhere".into(),
                "-javaagent:/cache/sieve-agent.jar=options".into(),
                "-Xmx128m".into(),
            ],
            temp.path(),
        );
        assert_eq!(paths, vec![agent.clone()]);
        let dir = prepare(temp.path()).unwrap();
        fs::create_dir(dir.join("agents")).unwrap();
        write_json(&dir.join("agents/other.json"), &agent.to_str().unwrap()).unwrap();
        let first = agent_inputs(&dir).unwrap();
        fs::write(&agent, "replacement").unwrap();
        let replaced = agent_inputs(&dir).unwrap();
        assert_ne!(first, replaced);
        fs::remove_file(&agent).unwrap();
        assert_ne!(replaced, agent_inputs(&dir).unwrap());
    }

    #[test]
    fn jar_slots_drop_the_version_and_keep_the_classifier() {
        let maven =
            "/r/com/fasterxml/jackson/core/jackson-databind/2.17.0/jackson-databind-2.17.0.jar";
        assert_eq!(slot(maven), "jackson-databind");
        let gradle =
            "/g/files-2.1/org.testcontainers/postgresql/1.20.1/abc123/postgresql-1.20.1.jar";
        assert_eq!(slot(gradle), "postgresql");
        assert_eq!(slot("/r/example/lib/1.0/lib-1.0-tests.jar"), "lib-tests");
        assert_eq!(slot("/elsewhere/lib/lib-1.0.jar"), "lib");
        assert_eq!(slot("/elsewhere/lib/annotations-13.0.jar"), "annotations");
        assert_eq!(slot("/elsewhere/gradle-worker.jar"), "gradle-worker");
        assert_eq!(slot("/elsewhere/h2.jar"), "h2");
    }

    #[test]
    fn version_bumps_rerun_the_users_of_the_bumped_jar_only() {
        let listing = |jars: &[(&str, &str)]| -> Listing {
            let mut l: Listing = jars
                .iter()
                .map(|(s, h)| (s.to_string(), h.to_string()))
                .collect();
            l.sort();
            l
        };
        let then = listing(&[("a", "a1"), ("b", "b1"), ("junit", "j1")]);
        let bumped = listing(&[("a", "a2"), ("b", "b1"), ("junit", "j1")]);
        let uses_a = Record {
            jars: [("a1", "a"), ("j1", "junit")]
                .into_iter()
                .map(|(h, s)| (h.into(), s.into()))
                .collect(),
            ..Record::default()
        };
        let uses_b = Record {
            jars: [("b1", "b"), ("j1", "junit")]
                .into_iter()
                .map(|(h, s)| (h.into(), s.into()))
                .collect(),
            ..Record::default()
        };
        assert_eq!(
            dependency_change(Some(&then), Some(&bumped), &uses_a).as_deref(),
            Some("Changed dependency: a")
        );
        assert_eq!(dependency_change(Some(&then), Some(&bumped), &uses_b), None);
        // A jar the record used that was never on the recorded class path cannot be a bump.
        let other_agent = Record {
            jars: [("x9", "jacoco")]
                .into_iter()
                .map(|(h, s)| (h.into(), s.into()))
                .collect(),
            ..Record::default()
        };
        assert_eq!(
            dependency_change(Some(&then), Some(&bumped), &other_agent),
            None
        );
        // Added, removed, or swapped artifacts are not bumps.
        let added = listing(&[("a", "a1"), ("b", "b1"), ("c", "c1"), ("junit", "j1")]);
        assert_eq!(
            dependency_change(Some(&then), Some(&added), &uses_b).as_deref(),
            Some("Build input changed: dependencies added or removed: +c")
        );
        let swapped = listing(&[("a", "a1"), ("d", "d1"), ("junit", "j1")]);
        assert_eq!(
            dependency_change(Some(&then), Some(&swapped), &uses_a).as_deref(),
            Some("Build input changed: dependencies added or removed: +d, -b")
        );
        // Without both listings the old rule holds.
        assert_eq!(
            dependency_change(None, Some(&bumped), &uses_b).as_deref(),
            Some("Build input changed")
        );
        assert_eq!(
            dependency_change(Some(&then), None, &uses_b).as_deref(),
            Some("Build input changed")
        );
    }

    fn shape(supers: &[&str]) -> Shape {
        Shape {
            shape: "s".into(),
            wiring: "w".into(),
            supers: supers.iter().map(|s| s.to_string()).collect(),
            ..Shape::default()
        }
    }

    #[test]
    fn hierarchy_follows_project_supertypes_and_subtypes() {
        let shapes: Snapshot = [
            ("a/Api", shape(&["java/lang/Object"])),
            ("a/Impl", shape(&["a/Base", "a/Api"])),
            ("a/Base", shape(&["java/lang/Object"])),
            ("a/Other", shape(&["a/Base"])),
            ("a/Unrelated", shape(&[])),
        ]
        .into_iter()
        .map(|(n, s)| (n.to_owned(), s))
        .collect();
        let related = hierarchy(&BTreeSet::from(["a/Impl"]), &shapes);
        assert_eq!(related, BTreeSet::from(["a/Api", "a/Base", "a/Impl"]));
        let related = hierarchy(&BTreeSet::from(["a/Api"]), &shapes);
        assert_eq!(related, BTreeSet::from(["a/Api", "a/Impl"]));
    }

    #[test]
    fn relative_paths_skip_scratch_and_outside_files() {
        let root = Path::new("/ws");
        assert_eq!(
            relative(root, "/ws/src/test/resources/../resources/a.json").as_deref(),
            Some("src/test/resources/a.json")
        );
        assert_eq!(
            relative(root, "/ws/./target/test-classes/a.json").as_deref(),
            Some("target/test-classes/a.json")
        );
        assert_eq!(relative(root, "/other/a.json"), None);
        assert_eq!(relative(root, "/ws/.sieve/records/x.json"), None);
        assert_eq!(relative(root, "/ws/target/surefire/tmp1"), None);
        assert_eq!(relative(root, "/ws/a/b/target/surefire/tmp1"), None);
        assert!(relative(root, "/ws/a/src/test/resources/target/surefire/x").is_some());
    }

    #[test]
    fn gradle_outputs_mark_test_source_sets() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(
            root.join("impact.json"),
            r#"{"tool":"gradle","modules":{".":[]}}"#,
        )
        .unwrap();
        // Before the first compilation, the conventional directories already count.
        let before = Layout::read(root).unwrap().outputs();
        assert!(before.contains(&(root.join("build/classes/kotlin/main"), false)));
        assert!(before.contains(&(root.join("build/resources/test"), true)));
        for dir in [
            "build/classes/kotlin/integTest",
            "build/classes/java/generated",
            "build/resources/integTest",
        ] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let after = Layout::read(root).unwrap().outputs();
        assert!(after.contains(&(root.join("build/classes/kotlin/integTest"), true)));
        assert!(after.contains(&(root.join("build/classes/java/generated"), false)));
        assert!(after.contains(&(root.join("build/resources/integTest"), true)));
        assert_eq!(after.len(), after.iter().collect::<BTreeSet<_>>().len());
        fs::write(
            root.join("impact.json"),
            r#"{"tool":"maven","modules":{".":[]}}"#,
        )
        .unwrap();
        assert_eq!(
            Layout::read(root).unwrap().outputs(),
            [
                (root.join("target/classes"), false),
                (root.join("target/test-classes"), true)
            ]
        );
    }

    #[test]
    fn reasons_come_from_the_jvm_that_ran_each_test() {
        let temp = tempfile::tempdir().unwrap();
        let run = temp.path().join("run");
        fs::create_dir_all(&run).unwrap();
        assert_eq!(jvm_pid(&run.join("decide-4711-99.tmp"), "decide"), "4711");
        assert_eq!(
            jvm_pid(&run.join("summary-4711-99.json"), "summary"),
            "4711"
        );
        let reasons = |unit: &str, it: &str| serde_json::json!({"a.UnitTest": unit, "a.FlowIT": it, "a.Base": "No record"});
        write_json(
            &run.join("decisions-1.json"),
            &reasons("Unchanged test record", "Invocation changed"),
        )
        .unwrap();
        write_json(
            &run.join("decisions-2.json"),
            &reasons("Invocation changed", "Changed method: a/B#c()V"),
        )
        .unwrap();
        let summary = |ran: &[&str], dropped: &[&str]| Summary {
            ran: ran.iter().map(|s| s.to_string()).collect(),
            dropped: dropped.iter().map(|s| s.to_string()).collect(),
            reliable: true,
            ..Summary::default()
        };
        write_json(
            &run.join("summary-1-5.json"),
            &summary(&[], &["a.UnitTest"]),
        )
        .unwrap();
        write_json(&run.join("summary-2-6.json"), &summary(&["a.FlowIT"], &[])).unwrap();
        let config: Config =
            serde_json::from_value(serde_json::json!({"tool": "maven", "modules": {".": []}}))
                .unwrap();
        let mut selection = config.all("test");
        summarize(temp.path(), &mut selection, BTreeSet::new()).unwrap();
        assert_eq!(selection.reasons["a.UnitTest"], "Unchanged test record");
        assert_eq!(selection.reasons["a.FlowIT"], "Changed method: a/B#c()V");
        assert_eq!(selection.reasons["a.Base"], "No record");
        assert_eq!(selection.mode, "SUBSET");
    }

    #[test]
    fn build_info_hashes_without_its_timestamp() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("META-INF/build-info.properties");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            "build.version=1\nbuild.time=2026-01-01T00\\:00\\:00Z\n",
        )
        .unwrap();
        let before = file_hash(&file);
        fs::write(
            &file,
            "build.version=1\nbuild.time=2026-02-02T00\\:00\\:00Z\n",
        )
        .unwrap();
        assert_eq!(file_hash(&file), before);
        fs::write(
            &file,
            "build.version=2\nbuild.time=2026-02-02T00\\:00\\:00Z\n",
        )
        .unwrap();
        assert_ne!(file_hash(&file), before);
        assert_eq!(file_hash(&temp.path().join("missing")), "-");
    }

    #[test]
    fn goals_replace_verify() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(!has_goals("maven", &args(&["-Pci", "-q", "-Dx=1"])));
        assert!(!has_goals("maven", &args(&["-P", "ci", "-pl", "."])));
        assert!(has_goals("maven", &args(&["test"])));
        assert!(has_goals("maven", &args(&["-P", "ci", "test"])));
        assert!(!has_goals(
            "gradle",
            &args(&["--tests", "a.BTest", "-Pci=1", "--offline"])
        ));
        assert!(!has_goals(
            "gradle",
            &args(&["-x", "detekt", "--console", "plain"])
        ));
        assert!(has_goals("gradle", &args(&["check"])));
        assert!(has_goals(
            "gradle",
            &args(&["--tests", "a.BTest", ":integrationTest"])
        ));
        assert!(explicit_tests(&args(&["--tests", "a.BTest"])));
        assert!(explicit_tests(&args(&["-Dtest=ATest"])));
        assert!(!explicit_tests(&args(&["-Pci", "check"])));
    }

    #[test]
    fn clean_after_deletions_build_and_generated_inputs() {
        let config: Config = serde_json::from_value(serde_json::json!({
            "tool": "maven", "modules": {".": []}, "generated": ["src/main/resources/api/**"]
        }))
        .unwrap();
        let tree = |entries: &[(&str, &str)]| -> BTreeMap<String, String> {
            entries
                .iter()
                .map(|(p, s)| (p.to_string(), s.to_string()))
                .collect()
        };
        let run = |compiled: bool, build: &str, tree: BTreeMap<String, String>| LastRun {
            compiled,
            build: build.into(),
            tree,
            ..LastRun::default()
        };
        let last = run(
            true,
            "b",
            tree(&[
                ("src/A.java", "1:1"),
                ("src/main/resources/api/x.yaml", "1:1"),
            ]),
        );
        assert!(clean_reason(&config, None, &last.tree, "b").is_some());
        assert_eq!(clean_reason(&config, Some(&last), &last.tree, "b"), None);
        let interrupted = run(false, "b", last.tree.clone());
        assert!(clean_reason(&config, Some(&interrupted), &last.tree, "b")
            .unwrap()
            .contains("did not compile or finish"));
        assert!(clean_reason(&config, Some(&last), &last.tree, "c").is_some());
        let edited = tree(&[
            ("src/A.java", "2:2"),
            ("src/main/resources/api/x.yaml", "1:1"),
        ]);
        assert_eq!(clean_reason(&config, Some(&last), &edited, "b"), None);
        let deleted = tree(&[("src/main/resources/api/x.yaml", "1:1")]);
        assert!(clean_reason(&config, Some(&last), &deleted, "b")
            .unwrap()
            .contains("src/A.java"));
        let generated = tree(&[
            ("src/A.java", "1:1"),
            ("src/main/resources/api/x.yaml", "3:3"),
        ]);
        assert!(clean_reason(&config, Some(&last), &generated, "b")
            .unwrap()
            .contains("Generated"));

        // `b` never compiled after `a`'s tests failed: its deleted file still needs `clean`.
        let config: Config = serde_json::from_value(
            serde_json::json!({"tool": "maven", "modules": {"a": [], "b": ["a"]}}),
        )
        .unwrap();
        let old = tree(&[("a/src/A.java", "1:1"), ("b/src/B.java", "1:1")]);
        let new = tree(&[("a/src/A.java", "2:2")]);
        let last = run(true, "b", old.clone());
        let only = |modules: &[&str]| modules.iter().map(|m| m.to_string()).collect();
        let (kept, compiled) =
            compiled_tree(&config, Some(&last), new.clone(), false, &only(&["a"]));
        assert!(compiled);
        assert_eq!(
            kept,
            tree(&[("a/src/A.java", "2:2"), ("b/src/B.java", "1:1")])
        );
        assert!(clean_reason(&config, Some(&run(true, "b", kept)), &new, "b").is_some());
        let (none, one, all) = (only(&[]), only(&["a"]), only(&["a", "b"]));
        let compiled =
            |last, success, tested| compiled_tree(&config, last, new.clone(), success, tested);
        assert_eq!(compiled(Some(&last), false, &all), (new.clone(), true));
        assert_eq!(compiled(None, true, &none), (new.clone(), true));
        // Compilation failed, or `b` is in an unknown state.
        assert!(!compiled(Some(&last), false, &none).1);
        assert!(!compiled(None, false, &one).1);
    }

    #[test]
    fn preserved_metadata_edits_change_the_key_and_clean_before_deciding() {
        let temp = tempfile::tempdir().unwrap();
        let config: Config =
            serde_json::from_value(serde_json::json!({"tool": "maven", "modules": {".": []}}))
                .unwrap();
        let source = temp.path().join("src/A.java");
        fs::create_dir_all(source.parent().unwrap()).unwrap();
        fs::write(&source, "return a + b;").unwrap();
        let last = LastRun {
            compiled: true,
            build: "b".into(),
            tree: tree(&config, temp.path()).unwrap(),
            ..LastRun::default()
        };
        let metadata = fs::metadata(&source).unwrap();
        fs::write(&source, "return a - b;").unwrap();
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(metadata.modified().unwrap()))
            .unwrap();
        let now = tree(&config, temp.path()).unwrap();
        assert_ne!(last.tree, now);
        assert!(clean_reason(&config, Some(&last), &now, "b")
            .unwrap()
            .contains("unchanged metadata"));
        let output = temp.path().join("target/classes/A.class");
        fs::create_dir_all(output.parent().unwrap()).unwrap();
        fs::write(&output, "old bytecode").unwrap();
        let before = output_state(temp.path()).unwrap();
        fs::write(&output, "new bytecode").unwrap();
        assert_ne!(before, output_state(temp.path()).unwrap());
    }

    #[test]
    fn execution_lock_allows_only_its_session_and_releases_without_deleting() {
        let temp = tempfile::tempdir().unwrap();
        let owner = Lock::acquire(temp.path(), "execution.lock").unwrap();
        fs::write(temp.path().join("session"), "session").unwrap();
        assert!(execution_guard(temp.path(), "session").unwrap().is_none());
        assert!(execution_guard(temp.path(), "").is_err());
        assert!(execution_guard(temp.path(), "old-session").is_err());
        drop(owner);
        assert!(temp.path().join("execution.lock").is_file());
        assert!(execution_guard(temp.path(), "session").is_err());
        assert!(execution_guard(temp.path(), "").unwrap().is_some());
    }

    #[test]
    fn only_generated_git_properties_are_volatile() {
        for name in ["git.dirty", "git.commit.id.describe-short", "jgitver.x"] {
            assert!(stamped_by_git(name), "{name}");
        }
        for name in ["git.url", "git.executable", "git.commit", "app.git.dirty"] {
            assert!(!stamped_by_git(name), "{name}");
        }
    }

    #[test]
    fn jgitver_is_skipped_by_default_where_maven_loads_it() {
        let temp = tempfile::tempdir().unwrap();
        let on = |levers: Levers, gradle: bool| {
            levers
                .with_defaults(temp.path(), gradle)
                .on
                .contains("jgitver")
        };
        // Without the extension there is nothing to skip.
        assert!(!on(Levers::default(), false));
        fs::create_dir(temp.path().join(".mvn")).unwrap();
        fs::write(temp.path().join(".mvn/extensions.xml"), "jgitver").unwrap();
        assert!(on(Levers::default(), false));
        let kept = Levers {
            on: BTreeSet::new(),
            off: BTreeSet::from(["jgitver".into()]),
        };
        assert!(!on(kept, false));
        assert!(!on(Levers::default(), true));
        // The default equals an explicit `--with jgitver`, which keys the same records.
        let explicit = Levers {
            on: BTreeSet::from(["jgitver".into()]),
            off: BTreeSet::new(),
        };
        assert_eq!(
            format!("{:?}", Levers::default().with_defaults(temp.path(), false)),
            format!("{explicit:?}")
        );
    }

    #[test]
    fn build_behavior_levers_require_explicit_adoption() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join(".mvn")).unwrap();
        fs::write(temp.path().join(".mvn/extensions.xml"), "jgitver").unwrap();
        let apply = |levers: Levers| {
            let mut command = Command::new("mvn");
            let mut executable = "mvn".to_owned();
            let mut args = Vec::new();
            let states = levers.apply(temp.path(), &mut executable, true, &mut command, &mut args);
            (states, args)
        };
        let (states, args) = apply(Levers::default());
        assert!(states.values().all(|s| s == "off"));
        assert!(args.is_empty());
        let (states, args) = apply(Levers {
            on: BTreeSet::from([
                "jgitver".into(),
                "repackage".into(),
                "kotlin-incremental".into(),
            ]),
            off: BTreeSet::new(),
        });
        assert_eq!(states["jgitver"], "on");
        assert_eq!(states["repackage"], "on");
        assert_eq!(states["kotlin-incremental"], "on");
        assert_eq!(
            args,
            [
                "-Djgitver.skip=true",
                "-Dspring-boot.repackage.skip=true",
                "-Dkotlin.compiler.incremental=true"
            ]
        );
    }

    #[test]
    fn context_changes_name_the_inputs_without_values() {
        let temp = tempfile::tempdir().unwrap();
        fs::create_dir(temp.path().join("contexts")).unwrap();
        let describe = |digest: &str, lines: &[&str]| {
            fs::write(
                temp.path().join("contexts").join(format!("{digest}.txt")),
                lines.join("\n") + "\n",
            )
            .unwrap();
        };
        describe(
            "aa",
            &["01 invocation", "02 property:user.dir", "03 env:STAGE"],
        );
        describe(
            "bb",
            &["01 invocation", "09 property:user.dir", "04 property:extra"],
        );
        assert_eq!(
            context_change(temp.path(), "aa", "bb"),
            "Invocation, JVM properties or declared environment changed: STAGE, extra, user.dir"
        );
        describe("cc", &["05 invocation"]);
        assert!(context_change(temp.path(), "aa", "cc").contains("the sieve invocation"));
        // Missing or unsafe descriptions keep the generic reason.
        for (old, new) in [("aa", "dd"), ("../aa", "bb"), ("", "bb")] {
            assert_eq!(
                context_change(temp.path(), old, new),
                "Invocation, JVM properties or declared environment changed"
            );
        }
    }

    #[test]
    fn request_patterns_overlap_by_segment() {
        assert!(overlap("/patients/{id}", "/patients/search"));
        assert!(overlap("/patients/{id}", "/patients/{patientId}"));
        assert!(!overlap(
            "/practitioners/{id}/day/{day}",
            "/practitioners/{id}/slots"
        ));
        assert!(!overlap("/patients", "/patients/{id}"));
        assert!(overlap("/files/**", "/files/a/b"));
        assert!(overlap("/a/{*rest}", "/a"));
        assert!(!overlap("/invoices/{id}/pdf", "/consultations/{id}/letter"));
    }
}
