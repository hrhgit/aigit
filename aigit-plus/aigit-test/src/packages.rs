//! Which packages a change can matter to.
//!
//! Cargo knows who links whom. It does not know that a test starts another
//! package's program or reads a file elsewhere in the repository. Tests say so
//! by writing the program's name or the path in a string, so that is looked for.
//! A string that merely looks like one adds a package too many. A name put
//! together at run time is missed, which the trunk tests are there to catch.

use crate::{Result, err};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
mod cargo;
mod go;

/// Everything is built differently after a change to one of these.
const WORKSPACE_FILES: [&str; 5] = [
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    ".cargo/config.toml",
];

/// How source reaches files outside its package.
const WAYS_OUT: [&str; 3] = ["MANIFEST_DIR", "manifest_dir", "\"../"];

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Scope {
    /// Packages with a changed file of their own.
    pub changed: Vec<String>,
    /// The others it can matter to, and why.
    pub affected: Vec<Affected>,
    #[serde(skip)]
    pub go: BTreeSet<String>,
    /// A wide Cargo request needs the tests that exercise a changed Go program.
    #[serde(skip)]
    pub runners: BTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Affected {
    pub package: String,
    pub why: Why,
    /// The package, program or path this is about.
    pub of: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Why {
    /// Links a package it matters to.
    DependsOn,
    /// Its tests name a program of a package it matters to.
    Starts,
    /// It names a changed path, or a directory above one.
    Reads,
    /// A file that decides how the whole workspace is built.
    Workspace,
}

impl Affected {
    pub(crate) fn text(&self) -> String {
        let Self { package, why, of } = self;
        match why {
            Why::DependsOn => format!("{package}（依赖 {of}）"),
            Why::Starts => format!("{package}（测试里写到程序 {of}）"),
            Why::Reads => format!("{package}（源码里写到 {of}）"),
            Why::Workspace => format!("{package}（{of} 变了）"),
        }
    }
}

#[derive(Deserialize)]
pub(crate) struct Target {
    pub name: String,
    pub kind: Vec<String>,
    src_path: PathBuf,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Language {
    #[default]
    Cargo,
    Go,
}

/// A package as the rules below need it.
#[derive(Default)]
struct Node {
    language: Language,
    external_tests: BTreeSet<String>,
    /// From the repository root, `/` between names.
    dir: String,
    targets: Vec<Target>,
    programs: BTreeSet<String>,
    links: BTreeSet<String>,
    test_links: BTreeSet<String>,
    /// Programs its tests name.
    starts: BTreeSet<String>,
    /// A helper's own tests are not linked into the tests using that helper.
    own_go_starts: BTreeSet<String>,
    /// Changed paths, or directories above them, that it names.
    reads: BTreeSet<String>,
}

type Nodes = BTreeMap<String, Node>;

#[derive(Default)]
pub(crate) struct Workspace {
    root: PathBuf,
    nodes: Nodes,
    default: Vec<String>,
}

pub(crate) fn scope(root: &Path, paths: &[String]) -> Result<Option<Scope>> {
    Workspace::load(root, paths, Language::Cargo)?
        .map(|mut workspace| workspace.scope(paths))
        .transpose()
}

impl Workspace {
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn load(root: &Path, paths: &[String], requested: Language) -> Result<Option<Self>> {
        let mut workspace = Self {
            root: root.to_owned(),
            ..Self::default()
        };
        cargo::load(root, &mut workspace)?;
        if paths.iter().any(|path| path == "go.mod") && !root.join("go.mod").is_file() {
            return err("go_list", "go.mod 已删除，无法确认原有的 Go 包");
        }
        if requested == Language::Go
            || paths
                .iter()
                .any(|path| path.ends_with(".go") || go::workspace_file(path))
        {
            go::load(root, &mut workspace.nodes)?;
        }
        Ok((!workspace.nodes.is_empty()).then_some(workspace))
    }

    pub(crate) fn scope(&mut self, paths: &[String]) -> Result<Scope> {
        let owners = Owners::new(&self.nodes);
        if self.names(Language::Cargo).next().is_some() {
            name(&self.root, &mut self.nodes, &owners, paths)?;
        }
        decide(&self.nodes, &owners, paths)
    }

    pub(crate) fn names(&self, language: Language) -> impl Iterator<Item = &str> {
        self.nodes
            .iter()
            .filter(move |(_, node)| node.language == language)
            .map(|(name, _)| name.as_str())
    }

    pub(crate) fn targets(&self, package: &str) -> &[Target] {
        self.nodes.get(package).map_or(&[], |node| &node.targets)
    }

    /// What a Cargo command in `dir` selects when it names no package.
    pub(crate) fn selected_in(&self, dir: &Path) -> Option<Vec<String>> {
        let (root, dir) = (self.root.canonicalize().ok()?, dir.canonicalize().ok()?);
        let at = dir.ancestors().find(|d| d.join("Cargo.toml").is_file())?;
        if at == root {
            return Some(self.default.clone());
        }
        let at = relative(at.strip_prefix(&root).ok()?);
        let mut nodes = self.nodes.iter();
        nodes
            .find(|(_, node)| node.language == Language::Cargo && node.dir == at)
            .map(|(name, _)| vec![name.clone()])
    }
}

fn relative(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

/// Fill in what every package names, reading its Rust files once.
fn name(root: &Path, nodes: &mut Nodes, owners: &Owners, paths: &[String]) -> Result<()> {
    let programs: HashSet<String> = nodes.values().flat_map(|n| n.programs.clone()).collect();
    let go_programs: HashSet<String> = nodes
        .values()
        .filter(|n| n.language == Language::Go)
        .flat_map(|n| n.programs.clone())
        .collect();
    let mut places: HashSet<&str> = HashSet::new();
    for path in paths {
        let mut at = path.as_str();
        places.insert(at);
        while let Some((parent, _)) = at.rsplit_once('/') {
            places.insert(parent);
            at = parent;
        }
    }
    // Code that only tests link is test code throughout.
    let linked: HashSet<String> = nodes.values().flat_map(|n| n.links.clone()).collect();
    let mut helpers: HashSet<String> = nodes.values().flat_map(|n| n.test_links.clone()).collect();
    helpers.retain(|name| !linked.contains(name));
    let out = aigit_plugin_kit::git::command(root)
        .args(["ls-files", "-z", "--cached", "--others"])
        .args(["--exclude-standard", "--", "*.rs"])
        .output()?;
    if !out.status.success() {
        return err("git", "列不出工作目录里的源码");
    }
    for file in String::from_utf8_lossy(&out.stdout).split_terminator('\0') {
        let Some((owner, test)) = owners.find(file) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(root.join(file)) else {
            // Deleted, but still in the index.
            continue;
        };
        let node = nodes.get_mut(owner).expect("owners come from nodes");
        let inside = file.strip_prefix(&node.dir).unwrap_or(file);
        let tests_from = if test || inside.contains("test") || helpers.contains(owner) {
            0
        } else {
            text.find("#[cfg(test)]").unwrap_or(text.len())
        };
        // Fixtures use names like `docs` too. Reaching a real one takes the way
        // out of the package.
        let leaves = WAYS_OUT.iter().any(|way| text.contains(way));
        let mut at = 0;
        for piece in text.split('"') {
            if programs.contains(piece) && at >= tests_from && !node.programs.contains(piece) {
                if (test || !helpers.contains(owner)) && go_programs.contains(piece) {
                    node.own_go_starts.insert(piece.to_owned());
                } else {
                    node.starts.insert(piece.to_owned());
                }
            }
            let place = piece.trim_start_matches("../").trim_end_matches('/');
            if leaves && places.contains(place) {
                node.reads.insert(place.to_owned());
            }
            at += piece.len() + 1;
        }
    }
    Ok(())
}

struct Owners {
    dirs: Vec<(String, String, Language)>,
    tests: BTreeMap<String, String>,
    has_go: bool,
}

impl Owners {
    fn new(nodes: &Nodes) -> Self {
        let mut dirs = Vec::new();
        let mut tests = BTreeMap::new();
        for (name, node) in nodes {
            dirs.push((name.clone(), node.dir.clone(), node.language));
            for path in &node.external_tests {
                tests.insert(path.clone(), name.clone());
            }
        }
        let has_go = nodes.values().any(|n| n.language == Language::Go);
        Self {
            dirs,
            tests,
            has_go,
        }
    }

    /// Explicit targets take precedence over directory ownership. A test can
    /// live beside the program it runs, outside its own Cargo package.
    fn find(&self, file: &str) -> Option<(&str, bool)> {
        if file.ends_with(".rs") {
            let mut at = file;
            loop {
                if let Some(name) = self.tests.get(at) {
                    return Some((name, true));
                }
                let Some((parent, _)) = at.rsplit_once('/') else {
                    break;
                };
                at = parent;
            }
        }
        let (name, dir, language) = self
            .dirs
            .iter()
            .filter(|(_, dir, language)| {
                (dir.is_empty() || inside(dir, file))
                    && (*language != Language::Go || !file.ends_with(".rs"))
                    && (*language != Language::Cargo || !file.ends_with(".go") || !self.has_go)
            })
            .max_by_key(|(_, dir, _)| dir.len())?;
        let file = file[dir.len()..].trim_start_matches('/');
        let test = match language {
            Language::Cargo => ["tests/", "benches/", "examples/"]
                .iter()
                .any(|prefix| file.starts_with(prefix)),
            Language::Go => file.ends_with("_test.go"),
        };
        Some((name, test))
    }
}

fn decide(nodes: &Nodes, owners: &Owners, paths: &[String]) -> Result<Scope> {
    let go: BTreeSet<String> = nodes
        .iter()
        .filter(|(_, node)| node.language == Language::Go)
        .map(|(name, _)| name.clone())
        .collect();
    let mut changed: BTreeSet<&str> = BTreeSet::new();
    // Changed in more than its own tests, so whoever links it is affected.
    let mut spreading: Vec<&str> = Vec::new();
    let mut why: BTreeMap<&str, (Why, String)> = BTreeMap::new();
    for path in paths {
        if WORKSPACE_FILES.contains(&path.as_str()) || go::workspace_file(path) {
            for (name, node) in nodes {
                if (node.language == Language::Go) != go::workspace_file(path) {
                    continue;
                }
                why.entry(name).or_insert((Why::Workspace, path.clone()));
                if node.language == Language::Go {
                    spreading.push(name);
                }
            }
        } else if let Some((name, test)) = owners.find(path) {
            changed.insert(name);
            if !test {
                spreading.push(name);
            }
        } else if path.ends_with(".go") && !go.is_empty() {
            return err("go_list", format!("找不到 {path} 所属的 Go 包"));
        }
    }
    // Linking carries on from package to package.
    let mut built: BTreeSet<&str> = spreading.iter().copied().collect();
    while let Some(of) = spreading.pop() {
        for (name, node) in nodes {
            if node.links.contains(of) && built.insert(name) {
                why.entry(name).or_insert((Why::DependsOn, of.to_owned()));
                spreading.push(name);
            }
        }
    }
    let programs: BTreeSet<&str> = built
        .iter()
        .flat_map(|name| nodes[*name].programs.iter().map(String::as_str))
        .collect();
    let go_programs: BTreeSet<&str> = built
        .iter()
        .filter(|name| go.contains(**name))
        .flat_map(|name| nodes[*name].programs.iter().map(String::as_str))
        .collect();
    let mut runners = BTreeSet::new();
    for (name, node) in nodes {
        // Its tests also use what their helpers link and start.
        let helpers = || {
            node.test_links
                .iter()
                .filter_map(|h| nodes.get_key_value(h))
        };
        if let Some((helper, _)) = helpers().find(|(h, _)| built.contains(h.as_str())) {
            why.entry(name).or_insert((Why::DependsOn, helper.clone()));
        }
        let starts = node
            .starts
            .iter()
            .chain(&node.own_go_starts)
            .chain(helpers().flat_map(|(_, h)| &h.starts));
        if starts.clone().any(|p| go_programs.contains(p.as_str())) {
            runners.insert(name.clone());
        }
        if let Some(program) = starts.into_iter().find(|p| programs.contains(p.as_str())) {
            why.entry(name).or_insert((Why::Starts, program.clone()));
        }
        // Its own files are in `changed` already.
        let mut reads = node.reads.iter();
        if let Some(path) = reads.find(|p| !inside(&node.dir, p)) {
            why.entry(name).or_insert((Why::Reads, path.clone()));
        }
    }
    Ok(Scope {
        go,
        runners,
        affected: why
            .into_iter()
            .filter(|(name, _)| !changed.contains(name))
            .map(|(name, (why, of))| Affected {
                package: name.to_owned(),
                why,
                of,
            })
            .collect(),
        changed: changed.into_iter().map(str::to_owned).collect(),
    })
}

fn inside(dir: &str, path: &str) -> bool {
    !dir.is_empty()
        && path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests;
