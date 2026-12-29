//! 按与内核一致的规则查找 `aigit-<名字>` 插件程序：
//! 1. `aigit.<名字>.program`（用户指定）或 `aigit.<名字>.registered`（自动登记），缺失不回退；
//! 2. 底座 bin/；
//! 3. `aigit.pluginPath`（多值，按配置顺序，只认存在的绝对路径目录，相对路径或找不到的目录忽略）；
//! 4. `PATH`（只认绝对路径目录）。

use crate::git::Git;
use crate::platform;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// 内核多值配置项：先于 `PATH` 搜索 `aigit-<名字>` 插件程序的绝对目录列表。
pub const PLUGIN_PATH_KEY: &str = "aigit.pluginPath";

/// 一次读齐 `aigit.pluginPath` 与全部显式和自动程序路径，供批量查找多个插件复用。
#[derive(Debug, Clone, Default)]
pub struct PluginLocator {
    dirs: Vec<PathBuf>,
    programs: BTreeMap<String, PathBuf>,
}

impl PluginLocator {
    /// 从仓库配置一次读取 `aigit.pluginPath` 与 `aigit.*.program`、`aigit.*.registered`。
    /// 读配置失败或 `git.common_dir` 为空时不报错停下，回退只搜 `PATH`。
    pub fn load(git: &Git) -> Self {
        if git.common_dir.as_os_str().is_empty() {
            return Self::default();
        }
        let Ok(entries) = git.config_regexp(r"^aigit\.(pluginpath|.+\.(program|registered))$")
        else {
            return Self::default();
        };
        let mut raw_dirs = Vec::new();
        let mut programs = BTreeMap::new();
        let mut registered = BTreeMap::new();
        for (key, value) in entries {
            if key == "aigit.pluginpath" {
                raw_dirs.push(value);
            } else if let Some((name, kind)) =
                key.strip_prefix("aigit.").and_then(|k| k.rsplit_once('.'))
            {
                let entries = if kind == "program" {
                    &mut programs
                } else {
                    &mut registered
                };
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    entries.remove(name);
                } else {
                    entries.insert(name.to_string(), PathBuf::from(trimmed));
                }
            }
        }
        registered.extend(programs);
        Self {
            dirs: parse_plugin_paths(&raw_dirs),
            programs: registered,
        }
    }

    /// 供测试或调用方直接构造：给定有效 `pluginPath` 目录与已登记的 `program` 映射。
    pub fn from_parts(dirs: Vec<PathBuf>, programs: BTreeMap<String, PathBuf>) -> Self {
        Self { dirs, programs }
    }

    /// 解析出的有效 `aigit.pluginPath` 目录（已过滤相对路径和不存在的目录）。
    pub fn dirs(&self) -> &[PathBuf] {
        &self.dirs
    }

    /// 按 `aigit.<name>.program` -> `aigit.<name>.registered` -> bin/ -> `aigit.pluginPath` -> 当前进程 `PATH` 找 `aigit-<name>`。
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        let path_var = std::env::var_os("PATH");
        self.find_with_path(name, path_var.as_deref())
    }

    /// 同 [`Self::find`]，显式传入 `path_var` 作为 `PATH`（便于隔离测试）。
    pub fn find_with_path(&self, name: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        if let Some(recorded) = self.programs.get(name) {
            return recorded.is_file().then(|| recorded.clone());
        }
        find_plugin_in_dirs_with_path(&self.dirs, name, path_var)
    }
}

/// 从原始配置值解析 `aigit.pluginPath`：保留存在的绝对目录，忽略相对路径或找不到的目录，保序去重。
pub fn parse_plugin_paths(raw: &[String]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for item in raw {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if path.is_absolute() && path.is_dir() && !dirs.contains(&path) {
            dirs.push(path);
        }
    }
    dirs
}

/// 读取仓库生效的 `aigit.pluginPath`（存在的绝对目录，按配置顺序）。
pub fn plugin_paths(git: &Git) -> Vec<PathBuf> {
    if git.common_dir.as_os_str().is_empty() {
        return vec![];
    }
    match git.config_all(PLUGIN_PATH_KEY) {
        Ok(raw) => parse_plugin_paths(&raw),
        Err(_) => vec![],
    }
}

/// 按与内核一致的顺序找插件 `name`（程序 `aigit-<name>`）：
/// `aigit.<name>.program` -> `aigit.<name>.registered` -> bin/ -> `aigit.pluginPath` -> `PATH`。
pub fn find_plugin(git: &Git, name: &str) -> Option<PathBuf> {
    PluginLocator::load(git).find(name)
}

/// 先按顺序在 `dirs`（仅存在的绝对目录）里找 `aigit-<name>`，再在当前进程 `PATH` 里找。
pub fn find_plugin_in_dirs(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH");
    find_plugin_in_dirs_with_path(dirs, name, path_var.as_deref())
}

fn find_plugin_in_dirs_with_path(
    dirs: &[PathBuf],
    name: &str,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    let root = std::env::var_os("AIGIT_INSTALL_ROOT")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| platform::home_dir().map(|h| h.join(".local/aigit")));
    find_in_installation(root.as_deref(), dirs, name, path_var)
}

/// 按给定安装根目录和搜索路径查找未登记的程序。
pub fn find_in_installation(
    root: Option<&Path>,
    dirs: &[PathBuf],
    name: &str,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    let program = format!("aigit-{name}");
    if let Some(root) = root
        && let Ok(root) = std::path::absolute(root)
        && let Some(found) = platform::find_in_dir(&root.join("bin"), &program)
    {
        return Some(found);
    }
    if let Some(found) = dirs
        .iter()
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .find_map(|dir| platform::find_in_dir(dir, &program))
    {
        return Some(found);
    }
    path_var.and_then(|p| platform::on_path_in(&program, p))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn make_exec(path: &std::path::Path) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, "#!/bin/sh\necho ok\n").unwrap();
        platform::set_executable(path).unwrap();
    }

    fn spawn_isolated(child_env: &str, test_name: &str) {
        let root = std::env::temp_dir().join(format!(
            "aigit-kit-plugin-path-{}-{}",
            std::process::id(),
            crate::now()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let gitconfig = root.join("gitconfig");
        fs::write(&gitconfig, "").unwrap();
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test_name, "--exact", "--nocapture"])
            .env(child_env, &root)
            .env("GIT_CONFIG_GLOBAL", &gitconfig)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", root.join(".config"))
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&root);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "child failed: {text}");
        assert!(text.contains("1 passed"), "child did not run test: {text}");
    }

    #[test]
    fn locator_prefers_recorded_then_plugin_path_order_then_path() {
        const CHILD: &str = "AIGIT_KIT_PLUGIN_PATH_CHILD";
        let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else {
            spawn_isolated(
                CHILD,
                "plugin_path::tests::locator_prefers_recorded_then_plugin_path_order_then_path",
            );
            return;
        };
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let init = crate::git::output(crate::git::command(&repo).args(["init", "-q"]), None)
            .expect("git init");
        assert_eq!(init.code, 0, "{}", init.stderr);

        let d1 = root.join("d1");
        let d2 = root.join("d2");
        let path_dir = root.join("path-bin");
        let pinned_dir = root.join("pinned");
        let missing_dir = root.join("missing");
        for d in [&d1, &d2, &path_dir, &pinned_dir] {
            fs::create_dir_all(d).unwrap();
        }

        let p_d1 = d1.join("aigit-demo");
        let p_d2 = d2.join("aigit-demo");
        let p_path = path_dir.join("aigit-demo");
        let p_only_d2 = d2.join("aigit-second");
        let p_only_path = path_dir.join("aigit-onpath");
        let p_pinned = pinned_dir.join("aigit-fixed");
        for p in [&p_d1, &p_d2, &p_path, &p_only_d2, &p_only_path, &p_pinned] {
            make_exec(p);
        }

        let git = Git::discover(&repo, false).unwrap();
        for val in [
            "./rel-ignored".to_string(),
            missing_dir.to_string_lossy().into_owned(),
            d1.to_string_lossy().into_owned(),
            d2.to_string_lossy().into_owned(),
        ] {
            git.checked(&["config", "--add", PLUGIN_PATH_KEY, &val])
                .unwrap();
        }
        git.checked(&["config", "aigit.fixed.registered", p_d1.to_str().unwrap()])
            .unwrap();
        git.checked(&["config", "aigit.another.registered", p_d2.to_str().unwrap()])
            .unwrap();
        assert_eq!(find_plugin(&git, "another").as_ref(), Some(&p_d2));
        git.checked(&["config", "aigit.fixed.program", p_pinned.to_str().unwrap()])
            .unwrap();
        git.checked(&[
            "config",
            "aigit.broken.program",
            root.join("gone/aigit-broken").to_str().unwrap(),
        ])
        .unwrap();
        make_exec(&d1.join("aigit-broken"));

        assert_eq!(plugin_paths(&git), vec![d1.clone(), d2.clone()]);
        let loc = PluginLocator::load(&git);
        let path_var = std::env::join_paths([&path_dir]).unwrap();

        assert_eq!(loc.find_with_path("demo", Some(&path_var)), Some(p_d1));
        assert_eq!(
            loc.find_with_path("second", Some(&path_var)),
            Some(p_only_d2)
        );
        assert_eq!(
            loc.find_with_path("onpath", Some(&path_var)),
            Some(p_only_path)
        );
        assert_eq!(loc.find_with_path("fixed", Some(&path_var)), Some(p_pinned));
        assert_eq!(loc.find_with_path("broken", Some(&path_var)), None);
        assert_eq!(
            loc.find_with_path("second", None),
            Some(d2.join("aigit-second"))
        );
        assert_eq!(loc.find_with_path("onpath", None), None);
    }
}
