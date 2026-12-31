//! Go lists one JSON object per package. Import paths identify packages even
//! when several directories have the same last component.
use super::{Language, Node, Nodes, relative};
use crate::{Error, Result, err};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Package {
    dir: PathBuf,
    import_path: String,
    name: String,
    #[serde(default)]
    imports: Vec<String>,
    #[serde(default)]
    test_imports: Vec<String>,
    #[serde(default)]
    x_test_imports: Vec<String>,
    #[serde(default)]
    incomplete: bool,
}

pub(super) fn workspace_file(path: &str) -> bool {
    matches!(path, "go.mod" | "go.sum" | "go.work" | "go.work.sum")
}

pub(super) fn load(root: &Path, nodes: &mut Nodes) -> Result<()> {
    if !root.join("go.mod").is_file() {
        return Ok(());
    }
    let out = Command::new("go")
        .args([
            "list",
            "-json=Dir,ImportPath,Name,Imports,TestImports,XTestImports,Incomplete",
            "./...",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| Error::new("go_list", format!("启动 go list 失败：{e}")))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return err("go_list", format!("go list 失败：{}", why.trim()));
    }
    let root = root.canonicalize()?;
    let packages = serde_json::Deserializer::from_slice(&out.stdout).into_iter::<Package>();
    let mut found = false;
    for package in packages {
        let package =
            package.map_err(|e| Error::new("go_list", format!("读不到 go list 的包信息：{e}")))?;
        let dir = package
            .dir
            .strip_prefix(&root)
            .map_err(|_| Error::new("go_list", "Go 包在仓库外"))?;
        if package.incomplete || nodes.contains_key(&package.import_path) {
            return err(
                "go_list",
                format!("包信息不完整或重名：{}", package.import_path),
            );
        }
        let mut node = Node {
            language: Language::Go,
            dir: relative(dir),
            links: package.imports.into_iter().collect(),
            test_links: package
                .test_imports
                .into_iter()
                .chain(package.x_test_imports)
                .collect(),
            ..Node::default()
        };
        if package.name == "main" {
            let program = package.dir.file_name().unwrap_or_default();
            node.programs.insert(program.to_string_lossy().into_owned());
        }
        nodes.insert(package.import_path, node);
        found = true;
    }
    if !found {
        return err("go_list", "go list 没有列出任何包");
    }
    Ok(())
}
