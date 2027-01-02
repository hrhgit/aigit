//! Cargo dependency checks for foreground diagnostics and agent hints.
use aigit_plugin_kit::git;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn metadata_command(root: &Path) -> Command {
    let mut cargo = Command::new("cargo");
    cargo
        .args([
            "metadata",
            "--format-version=1",
            "--all-features",
            "--locked",
            "--offline",
        ])
        .current_dir(root);
    cargo
}

pub fn build_input(path: &Path) -> bool {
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
pub struct Graph {
    packages: BTreeMap<String, Package>,
    build_scripts: BTreeSet<PathBuf>,
}

/// Callers check the resolved inputs against a cached tree or a targeted Git query.
pub struct Resolution {
    pub graph: Graph,
    pub manifests: BTreeSet<PathBuf>,
}

pub fn resolve(root: &Path, output: &[u8]) -> Option<Resolution> {
    let metadata: Metadata = serde_json::from_slice(output).ok()?;
    let workspace = metadata.workspace_root.strip_prefix(root).ok()?;
    let mut manifests = BTreeSet::from([workspace.join("Cargo.lock")]);
    let mut sources = BTreeMap::new();
    let mut build_scripts = BTreeSet::new();
    for package in metadata.packages {
        let source = if let Ok(manifest) = package.manifest_path.strip_prefix(root) {
            manifests.insert(manifest.to_owned());
            let dir = manifest.parent()?;
            for target in package.targets {
                let source = git::normalize_repo_path(target.src_path);
                let path = source.strip_prefix(root).ok()?;
                if target.kind.iter().any(|kind| kind == "custom-build") {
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
    Some(Resolution {
        graph: Graph {
            packages,
            build_scripts,
        },
        manifests,
    })
}

impl Graph {
    pub fn build_scripts(&self) -> &BTreeSet<PathBuf> {
        &self.build_scripts
    }

    /// `None` means an error or a dependency could not be tied to this graph.
    pub fn disjoint(&self, failed: &[String], changed: &[String]) -> Option<bool> {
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
