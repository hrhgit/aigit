//! 只在一个包里走的传递依赖。
//!
//! 引用按名字对上定义，不做类型推断，所以 `x.join()` 会连到仓库里任何一个叫
//! `join` 的定义；在本仓库上从一个测试文件一路走下去，几乎走遍整个仓库（量过：
//! 343 个能解析的文件走到 330 个）。跨包的引用误连最多，所以这里只沿同一个包里的
//! 引用走：包是离文件最近的、放着包清单（`Cargo.toml`、`package.json`、
//! `pyproject.toml`、`setup.py`）的目录，没有清单的算仓库根这一个包。
//! 跨包的依赖要靠别的来源（比如测试真跑起来时读过的文件）补上。

use crate::graph::Graph;
use crate::model::normalize_path;
use std::collections::{BTreeSet, VecDeque};

/// 认作包清单的文件名。
pub const PACKAGE_MANIFESTS: &[&str] =
    &["Cargo.toml", "package.json", "pyproject.toml", "setup.py"];

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

impl Graph {
    /// 放着包清单的目录（仓库根写成 `""`）。
    pub fn package_roots(&self) -> BTreeSet<String> {
        self.files
            .keys()
            .filter(|p| PACKAGE_MANIFESTS.contains(&p.rsplit('/').next().unwrap_or("")))
            .map(|p| parent(p).to_string())
            .collect()
    }

    /// `path` 所在的包：离它最近的包目录，都不是就是仓库根 `""`。
    pub fn package_of(roots: &BTreeSet<String>, path: &str) -> String {
        let mut dir = parent(path);
        loop {
            if roots.contains(dir) || dir.is_empty() {
                return dir.to_string();
            }
            dir = parent(dir);
        }
    }

    /// 从 `roots` 出发，只沿同一个包里的引用传递可达的文件（含存在的 `roots` 本身）。
    pub fn transitive_dependencies_in_package(&self, roots: &[&str]) -> Vec<String> {
        let packages = self.package_roots();
        let mut seen = BTreeSet::new();
        let mut queue = VecDeque::new();
        for raw in roots {
            let p = normalize_path(raw);
            if self.files.contains_key(&p) && seen.insert(p.clone()) {
                queue.push_back(p);
            }
        }
        while let Some(cur) = queue.pop_front() {
            let cur_fg = &self.files[&cur];
            let Some(fam) = cur_fg.lang_family() else {
                continue;
            };
            let pkg = Self::package_of(&packages, &cur);
            for r in &cur_fg.refs {
                let Some(locs) = self.index.defs(&r.name) else {
                    continue;
                };
                for (p, _) in locs {
                    if !seen.contains(p.as_ref())
                        && self.files[p.as_ref()].lang_family() == Some(fam)
                        && Self::package_of(&packages, p.as_ref()) == pkg
                    {
                        seen.insert(p.to_string());
                        queue.push_back(p.to_string());
                    }
                }
            }
        }
        seen.into_iter().collect()
    }
}
