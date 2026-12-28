//! Cargo's resolved graph, reused across hooks while its input files are unchanged.
use crate::core::place::Place;
use aigit_plugin_kit::{fsutil, git, hash};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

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
        for path in changed {
            let dir = Path::new(path)
                .ancestors()
                .find(|dir| package_dirs.contains(dir))?;
            if affected.contains(dir) {
                return Some(false);
            }
        }
        Some(true)
    }
}

pub(super) fn load(place: &Place, base: &str) -> Option<Graph> {
    let mut git = git::command_for(&place.repo_dirs());
    git.args(["ls-tree", "-r", "-z", base]);
    let out = git.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let files = String::from_utf8(out.stdout).ok()?;
    let mut tracked = BTreeSet::new();
    for record in files.split_terminator('\0') {
        let (object, path) = record.split_once('\t')?;
        if build_input(Path::new(path)) {
            if !object.starts_with("100644 blob ") && !object.starts_with("100755 blob ") {
                return None;
            }
            tracked.insert(Path::new(path));
        }
    }
    let inputs = fingerprint(place, &tracked)?;
    let cache = place.gitdir.join("aigit-agent-cargo-graph.json");
    if let Ok(bytes) = fs::read(&cache)
        && let Ok(graph) = serde_json::from_slice::<Graph>(&bytes)
        && graph.inputs == inputs
    {
        return Some(graph);
    }

    let out = Command::new("cargo")
        .args([
            "metadata",
            "--format-version=1",
            "--all-features",
            "--locked",
            "--offline",
        ])
        .current_dir(&place.cwd)
        .output()
        .ok()?;
    if !out.status.success() || fingerprint(place, &tracked)? != inputs {
        return None;
    }
    let metadata: Metadata = serde_json::from_slice(&out.stdout).ok()?;
    let workspace = metadata.workspace_root.strip_prefix(&place.root).ok()?;
    // An ignored lockfile or manifest could change resolution without showing
    // up in the version being compared with main.
    if !tracked.contains(workspace.join("Cargo.lock").as_path()) {
        return None;
    }
    let mut sources = BTreeMap::new();
    for package in metadata.packages {
        let source = if package.source.is_some() {
            Source::Remote
        } else if let Ok(manifest) = package.manifest_path.strip_prefix(&place.root) {
            if !tracked.contains(manifest) {
                return None;
            }
            Source::InRepo(manifest.parent()?.to_path_buf())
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
    let graph = Graph { inputs, packages };
    if let Ok(bytes) = serde_json::to_vec(&graph) {
        let _ = fsutil::write_atomic(&cache, &bytes, false, false);
    }
    Some(graph)
}

fn fingerprint(place: &Place, tracked: &BTreeSet<&Path>) -> Option<String> {
    let mut inputs = Vec::new();
    let mut add = |bytes: &[u8]| {
        inputs.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        inputs.extend_from_slice(bytes);
    };
    add(place.cwd.as_os_str().as_encoded_bytes());
    for path in tracked {
        add(path.as_os_str().as_encoded_bytes());
        add(&fs::read(place.root.join(path)).ok()?);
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
                        && !tracked.contains(relative)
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
