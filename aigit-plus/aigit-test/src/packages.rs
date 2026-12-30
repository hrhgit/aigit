//! Which packages of a Cargo workspace a change can matter to.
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
use std::process::Command;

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
struct Metadata {
    packages: Vec<Package>,
    /// Ids of what a command at the root selects by itself.
    workspace_default_members: Vec<String>,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    id: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Dependency {
    name: String,
    kind: Option<String>,
    path: Option<PathBuf>,
}

#[derive(Deserialize)]
pub(crate) struct Target {
    pub name: String,
    pub kind: Vec<String>,
}

/// A package as the rules below need it.
#[derive(Default)]
struct Node {
    /// From the repository root, `/` between names.
    dir: String,
    targets: Vec<Target>,
    programs: BTreeSet<String>,
    links: BTreeSet<String>,
    test_links: BTreeSet<String>,
    /// Programs its tests name.
    starts: BTreeSet<String>,
    /// Changed paths, or directories above them, that it names.
    reads: BTreeSet<String>,
}

type Nodes = BTreeMap<String, Node>;

pub(crate) struct Workspace {
    root: PathBuf,
    nodes: Nodes,
    default: Vec<String>,
}

/// `None` when `root` is not a Cargo workspace or package.
pub(crate) fn scope(root: &Path, paths: &[String]) -> Result<Option<Scope>> {
    Workspace::load(root)?
        .map(|mut workspace| workspace.scope(paths))
        .transpose()
}

impl Workspace {
    /// `None` when `root` is not a Cargo workspace or package.
    pub(crate) fn load(root: &Path) -> Result<Option<Self>> {
        if !root.join("Cargo.toml").is_file() {
            return Ok(None);
        }
        let out = Command::new("cargo")
            .args([
                "metadata",
                "--no-deps",
                "--offline",
                "--format-version",
                "1",
            ])
            .current_dir(root)
            .output()?;
        if !out.status.success() {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return err("cargo_metadata", format!("读不到包之间的关系：{why}"));
        }
        let metadata: Metadata = serde_json::from_slice(&out.stdout)?;
        let default = metadata
            .packages
            .iter()
            .filter(|package| metadata.workspace_default_members.contains(&package.id))
            .map(|package| package.name.clone())
            .collect();
        Ok(Some(Self {
            root: root.to_owned(),
            nodes: nodes(root, metadata.packages)?,
            default,
        }))
    }

    pub(crate) fn scope(&mut self, paths: &[String]) -> Result<Scope> {
        name(&self.root, &mut self.nodes, paths)?;
        Ok(decide(&self.nodes, paths))
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.nodes.keys().map(String::as_str)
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
            .find(|(_, node)| node.dir == at)
            .map(|(name, _)| vec![name.clone()])
    }
}

fn relative(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

fn nodes(root: &Path, packages: Vec<Package>) -> Result<Nodes> {
    let real = root.canonicalize()?;
    let mut nodes = Nodes::new();
    for package in packages {
        let dir = package.manifest_path.parent().unwrap_or(root);
        let dir = dir.canonicalize()?;
        let Ok(dir) = dir.strip_prefix(&real) else {
            continue;
        };
        let mut node = Node {
            dir: relative(dir),
            ..Node::default()
        };
        for target in &package.targets {
            if target.kind.iter().any(|kind| kind == "bin") {
                node.programs.insert(target.name.clone());
            }
        }
        node.targets = package.targets;
        for dependency in package.dependencies {
            if dependency.path.is_some() {
                match dependency.kind.as_deref() {
                    Some("dev") => node.test_links.insert(dependency.name),
                    _ => node.links.insert(dependency.name),
                };
            }
        }
        nodes.insert(package.name, node);
    }
    Ok(nodes)
}

/// Fill in what every package names, reading its Rust files once.
fn name(root: &Path, nodes: &mut Nodes, paths: &[String]) -> Result<()> {
    let programs: HashSet<String> = nodes.values().flat_map(|n| n.programs.clone()).collect();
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
    let owners: Vec<(String, String)> = nodes
        .iter()
        .map(|(name, node)| (name.clone(), node.dir.clone()))
        .collect();
    let out = aigit_plugin_kit::git::command(root)
        .args(["ls-files", "-z", "--cached", "--others"])
        .args(["--exclude-standard", "--", "*.rs"])
        .output()?;
    if !out.status.success() {
        return err("git", "列不出工作目录里的源码");
    }
    for file in String::from_utf8_lossy(&out.stdout).split_terminator('\0') {
        let Some(owner) = owner(&owners, file) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(root.join(file)) else {
            // Deleted, but still in the index.
            continue;
        };
        let node = nodes.get_mut(owner).expect("owners come from nodes");
        let inside = file[node.dir.len()..].trim_start_matches('/');
        let tests_from = if inside.contains("test") || helpers.contains(owner) {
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
                node.starts.insert(piece.to_owned());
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

/// The innermost package a file is in.
fn owner<'a>(owners: &'a [(String, String)], file: &str) -> Option<&'a str> {
    owners
        .iter()
        .filter(|(_, dir)| {
            dir.is_empty()
                || file
                    .strip_prefix(dir.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|(_, dir)| dir.len())
        .map(|(name, _)| name.as_str())
}

fn decide(nodes: &Nodes, paths: &[String]) -> Scope {
    let owners: Vec<(String, String)> = nodes
        .iter()
        .map(|(name, node)| (name.clone(), node.dir.clone()))
        .collect();
    let mut changed: BTreeSet<&str> = BTreeSet::new();
    // Changed in more than its own tests, so whoever links it is affected.
    let mut spreading: Vec<&str> = Vec::new();
    let mut why: BTreeMap<&str, (Why, String)> = BTreeMap::new();
    for path in paths {
        if WORKSPACE_FILES.contains(&path.as_str()) {
            for name in nodes.keys() {
                why.entry(name).or_insert((Why::Workspace, path.clone()));
            }
        } else if let Some(name) = owner(&owners, path) {
            changed.insert(name);
            let inside = path[nodes[name].dir.len()..].trim_start_matches('/');
            let own = ["tests/", "benches/", "examples/"];
            if !own.iter().any(|dir| inside.starts_with(dir)) {
                spreading.push(name);
            }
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
        let mut starts = node
            .starts
            .iter()
            .chain(helpers().flat_map(|(_, h)| &h.starts));
        if let Some(program) = starts.find(|p| programs.contains(p.as_str())) {
            why.entry(name).or_insert((Why::Starts, program.clone()));
        }
        // Its own files are in `changed` already.
        let mut reads = node.reads.iter();
        if let Some(path) = reads.find(|p| !inside(&node.dir, p)) {
            why.entry(name).or_insert((Why::Reads, path.clone()));
        }
    }
    Scope {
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
    }
}

fn inside(dir: &str, path: &str) -> bool {
    !dir.is_empty()
        && path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// `app` links `lib`. The tests of `suite` start the program of `app`
    /// through `kit`, those of `docs` read a file, `alone` has nothing to do
    /// with any of them.
    fn workspace(root: &Path) {
        let package = |name: &str, tables: &str, files: &[(&str, &str)]| {
            let manifest = format!(
                "[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n{tables}"
            );
            let manifest = ("Cargo.toml", manifest.as_str());
            for (file, text) in files.iter().chain([&manifest]) {
                let path = root.join("crates").join(name).join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
        };
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"3\"\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        let main = ("src/main.rs", "fn main() {}");
        let lib = ("src/lib.rs", "");
        package("lib", "", &[lib]);
        package(
            "app",
            "[dependencies]\nlib = { path = \"../lib\" }\n",
            &[main],
        );
        package("kit", "", &[("src/lib.rs", "fn start() { run(\"app\") }")]);
        package(
            "suite",
            "[dev-dependencies]\nkit = { path = \"../kit\" }\n",
            &[lib, ("tests/all.rs", "")],
        );
        package(
            "docs",
            "",
            &[
                lib,
                ("tests/all.rs", "include_str!(\"../../../guide/a.md\")"),
            ],
        );
        // Naming a program outside of tests does not start it, and a fixture's
        // directory is not the repository's.
        let main = ("src/main.rs", "fn main() { list(\"app\") }");
        let fixture = ("tests/all.rs", "write(temp.join(\"guide\"))");
        package("alone", "", &[main, fixture]);
        let git = |args: &[&str]| {
            let out = aigit_plugin_kit::git::command(root).args(args).output();
            assert!(out.unwrap().status.success());
        };
        git(&["init", "-q"]);
    }

    fn affected(scope: &Scope) -> Vec<(&str, Why, &str)> {
        let rows = scope.affected.iter();
        rows.map(|a| (a.package.as_str(), a.why, a.of.as_str()))
            .collect()
    }

    #[test]
    fn follows_links_started_programs_and_named_paths() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(scope(root, &["x".into()]).unwrap(), None);
        workspace(root);
        let of = |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|p| (*p).into()).collect();
            scope(root, &paths).unwrap().unwrap()
        };

        let seen = of(&["crates/lib/src/lib.rs"]);
        assert_eq!(seen.changed, ["lib"]);
        assert_eq!(
            affected(&seen),
            [
                ("app", Why::DependsOn, "lib"),
                ("kit", Why::Starts, "app"),
                ("suite", Why::Starts, "app")
            ]
        );
        assert_eq!(
            affected(&of(&["crates/kit/src/lib.rs"])),
            [("suite", Why::DependsOn, "kit")]
        );
        // Only the package's own tests can notice.
        let seen = of(&["crates/lib/tests/new.rs"]);
        assert_eq!((seen.changed.len(), seen.affected.len()), (1, 0));

        let seen = of(&["guide/a.md"]);
        assert!(seen.changed.is_empty());
        assert_eq!(affected(&seen), [("docs", Why::Reads, "guide/a.md")]);
        assert!(of(&["guide/b.md"]).affected.is_empty());

        let seen = of(&["Cargo.lock", "crates/lib/src/lib.rs"]);
        assert_eq!((seen.changed.len(), seen.affected.len()), (1, 5));
    }
}
