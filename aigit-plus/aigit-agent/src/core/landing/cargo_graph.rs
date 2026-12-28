//! Cargo's resolved graph, reused across hooks while its input files are unchanged.
use crate::core::place::Place;
use aigit_plugin_kit::platform::{TimedOutput, run_with_timeout};
use aigit_plugin_kit::{fsutil, git, hash};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

pub(super) fn build_input(path: &Path) -> bool {
    path.components().any(|part| part.as_os_str() == ".cargo")
        || path
            .file_name()
            .and_then(|p| p.to_str())
            .is_some_and(|name| {
                matches!(
                    name,
                    "Cargo.toml"
                        | "Cargo.lock"
                        | "build.rs"
                        | "rust-toolchain"
                        | "rust-toolchain.toml"
                        | "clippy.toml"
                        | ".clippy.toml"
                )
            })
}

#[derive(Deserialize)]
struct Metadata {
    workspace_root: PathBuf,
    packages: Vec<CargoPackage>,
    resolve: Resolve,
}

#[derive(Deserialize)]
struct CargoPackage {
    id: String,
    manifest_path: PathBuf,
    source: Option<String>,
    targets: Vec<Target>,
}

#[derive(Deserialize)]
struct Target {
    kind: Vec<String>,
    src_path: PathBuf,
}

#[derive(Deserialize)]
struct Resolve {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    dependencies: Vec<String>,
}

#[derive(Serialize, Deserialize)]
enum Source {
    InRepo(PathBuf),
    ExternalPath,
    Remote,
}

#[derive(Serialize, Deserialize)]
struct Package {
    source: Source,
    dependencies: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Graph {
    inputs: String,
    packages: BTreeMap<String, Package>,
    build_scripts: BTreeSet<PathBuf>,
}

#[derive(Serialize, Deserialize)]
struct CachedGraph {
    base: String,
    input_files: BTreeMap<PathBuf, String>,
    graph: Graph,
}

impl Graph {
    /// `None` means an error or a dependency could not be tied to this graph.
    pub(super) fn disjoint(&self, failed: &[String], changed: &[String]) -> Option<bool> {
        let mut pending = Vec::new();
        for id in failed {
            let package = self.packages.get(id)?;
            if !matches!(package.source, Source::InRepo(_)) {
                return None;
            }
            pending.push(id.as_str());
        }
        let mut seen = BTreeSet::new();
        let mut affected = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let package = self.packages.get(id)?;
            match &package.source {
                Source::InRepo(dir) => {
                    affected.insert(dir.as_path());
                }
                Source::ExternalPath => return None,
                Source::Remote => {}
            }
            pending.extend(package.dependencies.iter().map(String::as_str));
        }
        let package_dirs: BTreeSet<_> = self
            .packages
            .values()
            .filter_map(|p| match &p.source {
                Source::InRepo(dir) => Some(dir.as_path()),
                _ => None,
            })
            .collect();
        for path in changed.iter().map(Path::new) {
            if self.build_scripts.contains(path) {
                return Some(false);
            }
            let dir = path.ancestors().find(|dir| package_dirs.contains(dir))?;
            if affected.contains(dir) {
                return Some(false);
            }
        }
        Some(true)
    }
}

pub(super) fn load(place: &Place, base: &str) -> Option<Graph> {
    let cache = place.gitdir.join("aigit-agent-cargo-graph.json");
    let cached = fs::read(&cache)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<CachedGraph>(&bytes).ok());
    // The immutable base still names the same set of input paths. Check their
    // current contents without traversing the commit again on repeated errors.
    if let Some(entry) = &cached
        && entry.base == base
        && fingerprint(place, &entry.input_files, false)? == entry.graph.inputs
    {
        return cached.map(|entry| entry.graph);
    }
    let mut git = git::command_for(&place.repo_dirs());
    git.args(["ls-tree", "-r", "-z", base]);
    let out = git.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let files = String::from_utf8(out.stdout).ok()?;
    let mut inputs_in_tree = BTreeMap::new();
    for record in files.split_terminator('\0') {
        let (object, path) = record.split_once('\t')?;
        let path = Path::new(path);
        if build_input(path) {
            if !regular_file(object) {
                return None;
            }
            let (_, object_id) = object.rsplit_once(' ')?;
            inputs_in_tree.insert(path.to_path_buf(), object_id.to_owned());
        }
    }
    // Cargo reads the live worktree. Check that its inputs still match the
    // sampled base before resolving or reusing a graph from another base.
    let inputs = fingerprint(place, &inputs_in_tree, true)?;
    let graph = match cached {
        Some(entry) if entry.graph.inputs == inputs => entry.graph,
        _ => resolve(place, &files, &inputs_in_tree, inputs)?,
    };
    let entry = CachedGraph {
        base: base.to_owned(),
        input_files: inputs_in_tree,
        graph,
    };
    if let Ok(bytes) = serde_json::to_vec(&entry) {
        let _ = fsutil::write_atomic(&cache, &bytes, false, false);
    }
    Some(entry.graph)
}

fn resolve(
    place: &Place,
    files: &str,
    inputs_in_tree: &BTreeMap<PathBuf, String>,
    inputs: String,
) -> Option<Graph> {
    let mut cargo = Command::new("cargo");
    cargo
        .args([
            "metadata",
            "--format-version=1",
            "--all-features",
            "--locked",
            "--offline",
        ])
        .current_dir(&place.cwd);
    // Offline metadata can still wait for a package-cache lock taken by
    // another Cargo process. Bound that wait on the tool's response path.
    let TimedOutput::Completed(out) =
        run_with_timeout(&mut cargo, None, Some(Duration::from_secs(1))).ok()?
    else {
        return None;
    };
    if !out.status.success() || fingerprint(place, inputs_in_tree, false)? != inputs {
        return None;
    }
    let metadata: Metadata = serde_json::from_slice(&out.stdout).ok()?;
    let workspace = metadata.workspace_root.strip_prefix(&place.root).ok()?;
    // An ignored lockfile or manifest could change resolution without showing
    // up in the version being compared with main.
    if !inputs_in_tree.contains_key(workspace.join("Cargo.lock").as_path()) {
        return None;
    }
    let tracked: BTreeSet<_> = files
        .split_terminator('\0')
        .filter_map(|record| {
            let (object, path) = record.split_once('\t')?;
            regular_file(object).then_some(Path::new(path))
        })
        .collect();
    let mut sources = BTreeMap::new();
    let mut build_scripts = BTreeSet::new();
    for package in metadata.packages {
        let source = if let Ok(manifest) = package.manifest_path.strip_prefix(&place.root) {
            if !inputs_in_tree.contains_key(manifest) {
                return None;
            }
            let dir = manifest.parent()?;
            for target in package.targets {
                let source = git::normalize_repo_path(target.src_path);
                let path = source.strip_prefix(&place.root).ok()?;
                if target.kind.iter().any(|kind| kind == "custom-build") {
                    if !tracked.contains(path) {
                        return None;
                    }
                    build_scripts.insert(path.to_path_buf());
                } else if !path.starts_with(dir) {
                    return None;
                }
            }
            Source::InRepo(dir.to_path_buf())
        } else if package.source.is_some() {
            Source::Remote
        } else {
            Source::ExternalPath
        };
        sources.insert(package.id, source);
    }
    let packages = metadata
        .resolve
        .nodes
        .into_iter()
        .map(|node| {
            let source = sources.remove(&node.id)?;
            Some((
                node.id,
                Package {
                    source,
                    dependencies: node.dependencies,
                },
            ))
        })
        .collect::<Option<_>>()?;
    Some(Graph {
        inputs,
        packages,
        build_scripts,
    })
}

fn regular_file(object: &str) -> bool {
    object.starts_with("100644 blob ") || object.starts_with("100755 blob ")
}

fn fingerprint(
    place: &Place,
    tracked: &BTreeMap<PathBuf, String>,
    verify_base: bool,
) -> Option<String> {
    let mut inputs = Vec::new();
    let mut add = |bytes: &[u8]| {
        inputs.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        inputs.extend_from_slice(bytes);
    };
    add(place.cwd.as_os_str().as_encoded_bytes());
    for (path, object) in tracked {
        let contents = fs::read(place.root.join(path)).ok()?;
        if verify_base && !matches_blob(&contents, object) {
            return None;
        }
        add(path.as_os_str().as_encoded_bytes());
        add(&contents);
    }
    let home = std::env::var_os("CARGO_HOME")
        .map(|path| place.cwd.join(path))
        .or_else(|| std::env::home_dir().map(|path| path.join(".cargo")))?;
    for dir in place
        .cwd
        .ancestors()
        .map(|dir| dir.join(".cargo"))
        .chain([home])
    {
        for name in ["config", "config.toml"] {
            let path = dir.join(name);
            match fs::read(&path) {
                Ok(bytes) => {
                    if let Ok(relative) = path.strip_prefix(&place.root)
                        && !tracked.contains_key(relative)
                    {
                        return None;
                    }
                    add(path.as_os_str().as_encoded_bytes());
                    add(&bytes);
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    let env: BTreeMap<_, _> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            name == "PATH" || name.starts_with("CARGO_") || name.starts_with("RUSTUP_")
        })
        .collect();
    for (name, value) in env {
        add(name.as_encoded_bytes());
        add(value.as_encoded_bytes());
    }
    Some(hash::sha256_hex(&inputs))
}

fn matches_blob(contents: &[u8], object: &str) -> bool {
    let Ok(expected) = gix::ObjectId::from_hex(object.as_bytes()) else {
        return false;
    };
    let matches = |bytes| {
        gix::objs::compute_hash(expected.kind(), gix::objs::Kind::Blob, bytes)
            .is_ok_and(|actual| actual == expected)
    };
    if matches(contents) {
        return true;
    }
    // Git can check out text with CRLF while keeping LF in its blob.
    let mut normal = Vec::with_capacity(contents.len());
    for (i, &byte) in contents.iter().enumerate() {
        if byte != b'\r' || contents.get(i + 1) != Some(&b'\n') {
            normal.push(byte);
        }
    }
    normal.len() != contents.len() && matches(&normal)
}

#[cfg(test)]
mod tests {
    use super::matches_blob;

    #[test]
    fn resolves_only_against_the_sampled_cargo_file() {
        let git_file = b"[build]\njobs = 1\n";
        let object =
            gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, git_file)
                .unwrap()
                .to_string();
        assert!(matches_blob(git_file, &object));
        assert!(matches_blob(b"[build]\r\njobs = 1\r\n", &object));
        assert!(!matches_blob(b"[build]\r\njobs = 2\r\n", &object));
    }
}
