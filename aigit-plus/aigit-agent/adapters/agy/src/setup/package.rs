//! Embedded Antigravity (`agy`) plugin package template, rendering, and
//! duplicate-hook / strict-directory validation.

use aigit_host_agy::pre_tool_matcher;
use aigit_plugin_kit::owned::parents_real;
use serde_json::Value;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const PLUGIN_NAME: &str = "aigit-agent";
pub(super) const PROJECT_REL: &str = ".agents/plugins/aigit-agent";
pub(super) const PROJECT_REL_PATTERN: &str = ".agents/plugins/aigit-agent/";

const TEMPLATE_HOOKS: &str = include_str!("../../../../hosts/agy/hooks.json");
const TEMPLATE_PLUGIN: &[u8] = include_bytes!("../../../../hosts/agy/plugin.json");
const TEMPLATE_README: &[u8] = include_bytes!("../../../../hosts/agy/README.md");
const TEMPLATE_LOGO: &[u8] = include_bytes!("../../../../hosts/agy/assets/logo.svg");

const DIRECT_EVENTS: [&str; 3] = ["SessionStart", "PreInvocation", "Stop"];
const MATCHER_EVENTS: [&str; 2] = ["PreToolUse", "PostToolUse"];
const STOP_TIMEOUT_SECS: u64 = 630;

pub(super) struct Package {
    hooks: String,
}

impl Package {
    pub(super) fn new(program: &str) -> Result<Self, String> {
        if program.contains(['\r', '\n', '\0']) {
            return Err("agy 宿主路径不能含换行或空字节".into());
        }
        let quoted = format!("'{}'", program.replace('\'', "'\\''"));
        let mut doc: Value = serde_json::from_str(TEMPLATE_HOOKS).map_err(|e| e.to_string())?;
        let top = doc
            .as_object_mut()
            .filter(|m| m.len() == 1 && m.contains_key("aigit"))
            .ok_or("agy 模板 hooks.json 顶层必须仅包含 aigit 组")?;
        let group = top["aigit"]
            .as_object_mut()
            .filter(|m| m.len() == DIRECT_EVENTS.len() + MATCHER_EVENTS.len())
            .ok_or("agy 模板 hooks.json 必须包含全部五个事件")?;

        for event in DIRECT_EVENTS {
            let entries = group
                .get_mut(event)
                .and_then(Value::as_array_mut)
                .filter(|a| a.len() == 1)
                .ok_or_else(|| format!("agy 模板 {event} 必须仅含一条入口"))?;
            let entry = &mut entries[0];
            if entry["type"] != "command"
                || entry["command"] != format!("aigit-agent-agy hook {event}")
            {
                return Err(format!("agy 模板 {event} 命令不匹配"));
            }
            if event == "Stop" && entry["timeout"] != STOP_TIMEOUT_SECS {
                return Err("agy 模板 Stop 超时配置不匹配".into());
            }
            entry["command"] = Value::String(format!("{quoted} hook {event}"));
        }

        let expected_matcher = pre_tool_matcher();
        for event in MATCHER_EVENTS {
            let entries = group
                .get_mut(event)
                .and_then(Value::as_array_mut)
                .filter(|a| a.len() == 1)
                .ok_or_else(|| format!("agy 模板 {event} 必须仅含一组入口"))?;
            let entry = &mut entries[0];
            if event == "PreToolUse" && entry["matcher"].as_str() != Some(expected_matcher.as_str())
            {
                return Err("agy 模板 PreToolUse matcher 与适配器规则不一致".into());
            }
            let hooks = entry["hooks"]
                .as_array_mut()
                .filter(|a| a.len() == 1)
                .ok_or_else(|| format!("agy 模板 {event} 必须仅含一条命令"))?;
            if hooks[0]["type"] != "command"
                || hooks[0]["command"] != format!("aigit-agent-agy hook {event}")
            {
                return Err(format!("agy 模板 {event} 命令不匹配"));
            }
            hooks[0]["command"] = Value::String(format!("{quoted} hook {event}"));
        }

        let mut rendered = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        rendered.push('\n');
        Ok(Self { hooks: rendered })
    }

    pub(super) fn files(&self) -> [(&'static str, &[u8]); 4] {
        [
            ("plugin.json", TEMPLATE_PLUGIN),
            ("hooks.json", self.hooks.as_bytes()),
            ("README.md", TEMPLATE_README),
            ("assets/logo.svg", TEMPLATE_LOGO),
        ]
    }

    pub(super) fn hooks_bytes(&self) -> &[u8] {
        self.hooks.as_bytes()
    }

    pub(super) fn matches_file(&self, inner: &str, bytes: &[u8]) -> bool {
        self.files()
            .iter()
            .any(|(rel, expected)| *rel == inner && *expected == bytes)
    }

    /// Strict verification for the global installed directory
    /// (`~/.gemini/config/plugins/aigit-agent/`): no symlinks, no extra files,
    /// exact byte match on all four package files.
    pub(super) fn verify_strict_dir(&self, root: &Path) -> Result<bool, String> {
        if !real_dir_exists(root)? {
            return Ok(false);
        }
        only_entries(root, &["README.md", "assets", "hooks.json", "plugin.json"])?;
        only_entries(&root.join("assets"), &["logo.svg"])?;
        for (rel, expected) in self.files() {
            let file = root.join(rel);
            if !same_regular_file(&file, expected) {
                return Err(format!(
                    "agy 全局插件入口过期、路径不符或文件已修改，保留 {}，请核对来源并清理旧入口",
                    file.display()
                ));
            }
        }
        Ok(true)
    }

    /// Project-level verification: every package file must be a real regular file
    /// under real parent directories with exact byte match; extra user files are allowed.
    pub(super) fn matches_project_dir(&self, repo_root: &Path, dst: &Path) -> bool {
        self.files().iter().all(|(inner, expected)| {
            let rel = target_rel(inner);
            parents_real(repo_root, &rel) && same_regular_file(&dst.join(inner), expected)
        })
    }

    pub(super) fn any_project_slot_occupied(&self, dst: &Path) -> bool {
        self.files()
            .iter()
            .any(|(inner, _)| fs::symlink_metadata(dst.join(inner)).is_ok())
    }

    /// Remove a strictly verified global package directory without recursive deletion.
    pub(super) fn remove_verified_dir(&self, root: &Path) -> Result<(), String> {
        if !self.verify_strict_dir(root)? {
            return Ok(());
        }
        for (rel, _) in self.files() {
            fs::remove_file(root.join(rel))
                .map_err(|e| format!("清理 {} 失败：{e}", root.join(rel).display()))?;
        }
        fs::remove_dir(root.join("assets"))
            .map_err(|e| format!("清理 {} 失败：{e}", root.join("assets").display()))?;
        fs::remove_dir(root).map_err(|e| format!("清理 {} 失败：{e}", root.display()))
    }

    /// Materialize the four rendered files into an isolated staging directory for
    /// `agy plugin install <stage>`.
    pub(super) fn stage_temp(&self) -> Result<StagedPackage, String> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("aigit-agent-agy-pkg-{}-{n}", std::process::id()));
        let write = || -> io::Result<()> {
            fs::create_dir(&dir)?;
            fs::create_dir(dir.join("assets"))?;
            for (rel, bytes) in self.files() {
                fs::File::create_new(dir.join(rel))?.write_all(bytes)?;
            }
            Ok(())
        };
        if let Err(err) = write() {
            cleanup_stage(&dir);
            return Err(format!("准备 agy 临时插件包 {} 失败：{err}", dir.display()));
        }
        Ok(StagedPackage { dir })
    }
}

pub(super) struct StagedPackage {
    dir: PathBuf,
}

impl StagedPackage {
    pub(super) fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for StagedPackage {
    fn drop(&mut self) {
        cleanup_stage(&self.dir);
    }
}

fn cleanup_stage(dir: &Path) {
    for rel in ["plugin.json", "hooks.json", "README.md", "assets/logo.svg"] {
        let _ = fs::remove_file(dir.join(rel));
    }
    let _ = fs::remove_dir(dir.join("assets"));
    let _ = fs::remove_dir(dir);
}

pub(super) fn target_rel(inner: &str) -> String {
    format!("{PROJECT_REL}/{inner}")
}

pub(super) fn inner_rel(rel: &str) -> &str {
    rel.strip_prefix(PROJECT_REL)
        .map(|s| s.trim_start_matches('/'))
        .unwrap_or(rel)
}

pub(super) fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

pub(super) fn same_regular_file(path: &Path, expected: &[u8]) -> bool {
    is_regular_file(path) && fs::read(path).is_ok_and(|b| b == expected)
}

pub(super) fn real_dir_exists(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_dir() => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        _ => Err(format!(
            "agy 插件目录含软链接或异常，保留 {}",
            path.display()
        )),
    }
}

fn only_entries(dir: &Path, expected: &[&str]) -> Result<(), String> {
    let problem = || {
        format!(
            "agy 全局插件目录含旧版、软链接或额外文件，保留 {}，请核对后清理",
            dir.display()
        )
    };
    if !real_dir_exists(dir)? {
        return Err(problem());
    }
    let mut count = 0usize;
    for entry in fs::read_dir(dir).map_err(|_| problem())? {
        let entry = entry.map_err(|_| problem())?;
        if !expected.iter().any(|name| entry.file_name() == *name) {
            return Err(problem());
        }
        count += 1;
    }
    if count != expected.len() {
        return Err(problem());
    }
    Ok(())
}

/// Reject standalone `hooks.json` files outside our plugin directory that also
/// invoke `aigit-agent` or `aigit-agent-agy`, so each lifecycle event keeps one entry.
pub(super) fn check_no_standalone_hooks(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        if let Ok(text) = fs::read_to_string(path)
            && text.contains("aigit-agent")
        {
            return Err(format!(
                "检测到冲突或重复的 aigit-agent hook 配置 {}，请清理后重试（同一事件只能保留一个入口）",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Regular `hooks.json` (not a symlink) that differs from our rendered package
/// and already references `aigit-agent` (e.g. an unmanaged legacy or manual install).
pub(super) fn is_unowned_aigit_hooks(path: &Path, expected_hooks: &[u8]) -> bool {
    if !is_regular_file(path) {
        return false;
    }
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    bytes != expected_hooks && String::from_utf8_lossy(&bytes).contains("aigit-agent")
}
