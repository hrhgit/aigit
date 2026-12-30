//! `demo-host` + `aigit-disk` 交叉联测共用测试夹具：复用 `common::setup_lab` 的预编译二进制与隔离 `PATH`，
//! 剥离假 `claude` 使内置对照只保留 `agy`，并将家目录环境变量隔离到独立空目录。

use crate::common::set_worktree_age;
use crate::common::setup_lab::{find_dir, setup_lab, setup_project};
use aigit_plugin_kit::platform;
use aigit_test_kit::{RunOut, TestRepo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEMO_CFG: &str = ".demo-host/aigit-agent.json";
pub const AGY_HOOKS: &str = ".agents/plugins/aigit-agent/hooks.json";
pub const AGY_DIR: &str = ".agents/plugins/aigit-agent";

pub struct DemoLab {
    pub repo: TestRepo,
    pub home: PathBuf,
    pub adapter: PathBuf,
}

pub fn host_asset(parts: &[&str]) -> PathBuf {
    let mut path = aigit_test_kit::manifest_dir()
        .parent()
        .expect("aigit-plus")
        .join("aigit-agent");
    for part in parts {
        path = path.join(part);
    }
    assert!(path.exists(), "missing host asset: {}", path.display());
    path
}

impl DemoLab {
    pub fn new(name: &str, register_demo: bool, copy_adapter: bool) -> Self {
        let mut repo = setup_lab(name);
        let _ = fs::remove_file(repo.bin_dir.join("claude"));

        let home = repo.root.join("home");
        fs::create_dir_all(&home).unwrap();
        let agent_bin = repo.bin_dir.join("aigit-agent");
        for (k, v) in [
            ("HOME", home.display().to_string()),
            (
                "XDG_CONFIG_HOME",
                home.join(".config").display().to_string(),
            ),
            (
                "CLAUDE_CONFIG_DIR",
                home.join(".claude").display().to_string(),
            ),
            (
                "CODEX_HOME",
                repo.root
                    .canonicalize()
                    .unwrap()
                    .join("home/.codex")
                    .display()
                    .to_string(),
            ),
            ("DSH_HOME", home.join(".dsh").display().to_string()),
            ("AIGIT_DEMO_HOST_ID", "demo".into()),
            ("AIGIT_DEMO_DROP_ACK", String::new()),
            ("AIGIT_DEMO_WAKE_OUTCOME", String::new()),
            ("AIGIT_AGENT_BIN", agent_bin.display().to_string()),
        ] {
            repo.set_env(k, v);
        }

        let src = host_asset(&["examples", "demo-host", "aigit-agent-demo"]);
        let adapter = if copy_adapter {
            let dst_dir = repo.root.join("adapters");
            let dst = dst_dir.join("aigit-agent-demo");
            fs::create_dir_all(&dst_dir).unwrap();
            fs::copy(&src, &dst).unwrap();
            aigit_plugin_kit::platform::set_executable(&dst).unwrap();
            let pkg_src = src.parent().unwrap().join("demo_host");
            let pkg_dst = dst_dir.join("demo_host");
            fs::create_dir_all(&pkg_dst).unwrap();
            for entry in fs::read_dir(&pkg_src).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_file() && path.extension().is_some_and(|e| e == "py") {
                    fs::copy(&path, pkg_dst.join(entry.file_name())).unwrap();
                }
            }
            dst
        } else {
            src
        };
        if register_demo {
            let p = adapter.to_str().unwrap();
            repo.git(
                &repo.repo,
                &["config", "--local", "aigit-agent.host.demo.path", p],
            );
        }
        Self {
            repo,
            home,
            adapter,
        }
    }

    pub fn git(&self, args: &[&str]) -> String {
        self.repo.git(&self.repo.repo, args)
    }

    pub fn setup_in(&self, dir: &Path, args: &[&str]) -> RunOut {
        setup_project(&self.repo, dir, args)
    }

    pub fn setup(&self, args: &[&str]) -> RunOut {
        self.setup_in(&self.repo.repo, args)
    }

    pub fn du_json(&self) -> Value {
        let out = self
            .repo
            .aigit_plain(&self.repo.repo, &["disk", "du", "--json"], &[], None);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        out.json
    }

    pub fn prune_one(&self, wt: &Path) -> RunOut {
        let expire = if platform::supports_process_table() {
            "now"
        } else {
            set_worktree_age(wt, 7_200);
            "1h"
        };
        let args = [
            "disk",
            "prune",
            "--expire",
            expire,
            "--json",
            wt.to_str().unwrap(),
        ];
        let out = self.repo.aigit_plain(&self.repo.repo, &args, &[], None);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        out
    }

    pub fn add_detached(&self, path: &Path) {
        self.git(&[
            "worktree",
            "add",
            "-q",
            "--detach",
            path.to_str().unwrap(),
            "main",
        ]);
    }

    pub fn force_recreate(&self, wt: &Path) {
        self.git(&["worktree", "remove", "--force", wt.to_str().unwrap()]);
        self.add_detached(wt);
        assert!(!self.manifest_of(wt).exists());
    }

    pub fn manifest_of(&self, wt: &Path) -> PathBuf {
        let git_dir = self.repo.git(wt, &["rev-parse", "--absolute-git-dir"]);
        Path::new(&git_dir).join("aigit-generated.json")
    }

    pub fn exclude_text(&self) -> String {
        fs::read_to_string(self.repo.repo.join(".git/info/exclude")).unwrap_or_default()
    }

    /// Nothing but the list of connected repositories, which `aigit init` keeps.
    pub fn assert_home_untouched(&self) {
        let registry = self.home.join(".local/aigit");
        let known = [registry.join("repos.json"), registry.join(".repos.lock")];
        let mut written = Vec::new();
        let mut dirs = vec![self.home.clone()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    if !registry.starts_with(&path) {
                        written.push(path.clone());
                    }
                    dirs.push(path);
                } else if !known.contains(&path) {
                    written.push(path);
                }
            }
        }
        assert!(written.is_empty(), "isolated HOME was written: {written:?}");
    }

    pub fn assert_demo_registration(&self) {
        let got = self.git(&["config", "--local", "--get", "aigit-agent.host.demo.path"]);
        assert_eq!(got, self.adapter.to_string_lossy());
    }

    pub fn branch_exists(&self, branch: &str) -> bool {
        let refname = format!("refs/heads/{branch}");
        self.repo
            .git_try(&self.repo.repo, &["show-ref", "--verify", &refname])
            .code
            == 0
    }
}

pub fn assert_kept<'a>(pr_json: &'a Value, name: &str, reason: &str) -> &'a Value {
    let row = find_dir(pr_json, name);
    assert_eq!(row["verdict"], "keep", "{row}");
    assert_eq!(row["reason"], reason, "{row}");
    row
}

pub fn unproven_entries(entry: &Value) -> Vec<(String, String)> {
    entry["unproven"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|u| {
            (
                u["path"].as_str().unwrap_or("").into(),
                u["why"].as_str().unwrap_or("").into(),
            )
        })
        .collect()
}
