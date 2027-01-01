use super::*;
use crate::attribution::Owners;
use std::{collections::BTreeMap, path::PathBuf, process::Command};

fn build_input(path: &Path) -> bool {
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

enum Source {
    InRepo(PathBuf),
    ExternalPath,
    Remote,
}

struct Package {
    source: Source,
    dependencies: Vec<String>,
}

struct Graph {
    packages: BTreeMap<String, Package>,
    build_scripts: BTreeSet<PathBuf>,
}

impl Graph {
    /// `None` means an error or a dependency could not be tied to this graph.
    fn disjoint(&self, failed: &[String], changed: &[String]) -> Option<bool> {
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

pub(super) fn disjoint(
    repo: &Repo,
    root: &Path,
    base: &str,
    failed: &[String],
    changed: &[String],
) -> Option<bool> {
    if changed.iter().any(|path| build_input(Path::new(path))) {
        return None;
    }
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--format-version=1",
            "--all-features",
            "--locked",
            "--offline",
        ])
        .current_dir(root)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let metadata: Metadata = serde_json::from_slice(&out.stdout).ok()?;
    let workspace = metadata.workspace_root.strip_prefix(root).ok()?;
    let mut inputs = BTreeSet::from([workspace.join("Cargo.lock")]);
    let mut sources = BTreeMap::new();
    let mut build_scripts = BTreeSet::new();
    for package in metadata.packages {
        let source = if let Ok(manifest) = package.manifest_path.strip_prefix(root) {
            inputs.insert(manifest.to_owned());
            let dir = manifest.parent()?;
            for target in package.targets {
                let source = git::normalize_repo_path(target.src_path);
                let path = source.strip_prefix(root).ok()?;
                if target.kind.iter().any(|kind| kind == "custom-build") {
                    inputs.insert(path.to_owned());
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
    // Only ask Git for the build inputs identified by metadata.
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", base, "--"];
    for path in &inputs {
        args.push(path.to_str()?);
    }
    let tracked = repo.checked(&args).ok()?.records();
    if tracked.len() != inputs.len()
        || tracked
            .iter()
            .any(|row| !row.starts_with("100644 blob ") && !row.starts_with("100755 blob "))
    {
        return None;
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
    Graph {
        packages,
        build_scripts,
    }
    .disjoint(failed, changed)
}

// rustc E0061 links the call to the declaration in a child span. Check the exact
// signature against both revisions, even when another file in the package moved.
pub(super) fn interface(repo: &Repo, root: &Path, sample: &Sample, text: &str) -> Option<Value> {
    for line in text.lines().filter(|l| l.trim_start().starts_with('{')) {
        let item: Value = serde_json::from_str(line).ok()?;
        let msg = &item["message"];
        if item["reason"] != "compiler-message" || msg["code"]["code"] != "E0061" {
            continue;
        }
        for child in msg["children"].as_array()? {
            for span in child["spans"].as_array()? {
                if span["is_primary"] != true {
                    continue;
                }
                let path = span["file_name"].as_str()?;
                let row = span["line_start"].as_u64()?;
                let source = span["text"][0]["text"].as_str()?;
                let (signature, _) = source.split_once('{')?;
                let (_, args) = signature.split_once("fn ")?;
                let (name, _) = args.split_once('(')?;
                if name.is_empty() || !signature.contains(')') {
                    continue;
                }
                let range = format!("{row},{row}");
                let blame = repo
                    .ok(&[
                        "blame",
                        "--first-parent",
                        "--porcelain",
                        "-L",
                        &range,
                        &sample.base,
                        "--",
                        path,
                    ])
                    .ok()?;
                let commit = blame.split_whitespace().next()?;
                if !blame.lines().any(|l| l.strip_prefix('\t') == Some(source)) {
                    return None;
                }
                let parent = format!("{commit}^1");
                let diff = repo
                    .ok(&["diff", "-U0", &parent, commit, "--", path])
                    .ok()?;
                let decl = format!("fn {name}(");
                let arity = |line: &str| {
                    let (_, rest) = line.split_once(&decl)?;
                    let (params, _) = rest.split_once(')')?;
                    if params.contains(['(', '<', '[']) {
                        return None;
                    }
                    Some(params.split(',').filter(|p| !p.trim().is_empty()).count())
                };
                let now = arity(signature)?;
                let mut previous = diff.lines().filter_map(|l| arity(l.strip_prefix('-')?));
                if previous.next()? == now || previous.next().is_some() {
                    continue;
                }
                let owners = Owners::load(repo, [commit].into_iter()).ok()?;
                let dir = owners.local_dir(commit)?;
                if Path::new(dir).canonicalize().ok()? == root.canonicalize().ok()? {
                    return None;
                }
                return Some(json!({"commit":commit,"dir":dir,"path":path,"line":row,"name":name}));
            }
        }
    }
    None
}
