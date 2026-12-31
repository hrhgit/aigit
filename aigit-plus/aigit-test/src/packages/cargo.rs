use super::{Node, Nodes, Target, Workspace, relative};
use crate::{Result, err};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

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

pub(super) fn load(root: &Path, workspace: &mut Workspace) -> Result<()> {
    if !root.join("Cargo.toml").is_file() {
        return Ok(());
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
    workspace.default = default;
    nodes(root, metadata.packages, &mut workspace.nodes)
}

fn nodes(root: &Path, packages: Vec<Package>, nodes: &mut Nodes) -> Result<()> {
    let real = root.canonicalize()?;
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
            if target.kind.iter().any(|kind| kind == "test")
                && !target.src_path.starts_with(real.join(dir).join("tests"))
            {
                let Some(parent) = target.src_path.parent() else {
                    continue;
                };
                let parent = parent.canonicalize()?;
                let Ok(parent) = parent.strip_prefix(&real) else {
                    continue;
                };
                let file = parent.join(target.src_path.file_name().unwrap_or_default());
                node.external_tests.insert(relative(&file));
                // Test modules (e.g. common/mod.rs) sit beside the entry point.
                if parent.ends_with("tests") {
                    node.external_tests.insert(relative(parent));
                }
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
    Ok(())
}
