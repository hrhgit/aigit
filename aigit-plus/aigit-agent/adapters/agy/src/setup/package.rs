//! Embedded Antigravity (`agy`) plugin package template, rendering, and
//! duplicate-hook / managed-directory validation.

use aigit_host_agy::pre_tool_matcher;
use aigit_host_kit::setup::{BundleState, inspect_bundle, remove_bundle, write_marker};
use aigit_plugin_kit::owned::parents_real;
use serde_json::Value;
use std::collections::BTreeMap;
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

    pub(super) fn matches_file(&self, inner: &str, bytes: &[u8]) -> bool {
        self.files()
            .iter()
            .any(|(rel, expected)| *rel == inner && *expected == bytes)
    }

    /// Inspect global dir (`~/.gemini/config/plugins/aigit-agent/`) via sibling digest marker.
    pub(super) fn inspect_global_dir(
        &self,
        root: &Path,
        marker: &Path,
    ) -> Result<BundleState, String> {
        let files = self.files();
        inspect_bundle(root, marker, &files, unmarked_aigit_agy)
    }

    /// Project-level probe only verifies functional global files (`plugin.json` + `hooks.json`),
    /// ignoring harmless `README.md`/`assets/logo.svg` differences across versions.
    pub(super) fn global_ready_for_project(&self, root: &Path) -> bool {
        same_regular_file(&root.join("plugin.json"), TEMPLATE_PLUGIN)
            && same_regular_file(&root.join("hooks.json"), self.hooks.as_bytes())
    }

    pub(super) fn write_global_marker(&self, marker: &Path) -> Result<(), String> {
        let files = self.files();
        write_marker(marker, &files)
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

    /// Remove a verified managed global package directory and its sibling marker.
    pub(super) fn remove_managed_dir(&self, root: &Path, marker: &Path) -> Result<(), String> {
        remove_bundle(root, marker)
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

fn unmarked_aigit_agy(actual: &BTreeMap<String, Vec<u8>>) -> bool {
    let plugin_ok = actual
        .get("plugin.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| v["name"] == PLUGIN_NAME);
    let hooks_ok = actual
        .get("hooks.json")
        .and_then(|b| serde_json::from_slice::<Value>(b).ok())
        .is_some_and(|v| is_aigit_agy_hooks(&v));
    let readme_ok = actual
        .get("README.md")
        .is_some_and(|b| b == TEMPLATE_README);
    let logo_ok = actual
        .get("assets/logo.svg")
        .is_some_and(|b| b == TEMPLATE_LOGO);
    plugin_ok && hooks_ok && readme_ok && logo_ok
}

fn is_aigit_agy_hooks(doc: &Value) -> bool {
    let Some(top) = doc.as_object() else {
        return false;
    };
    if top.len() != 1 {
        return false;
    }
    let Some(group) = top.get("aigit").and_then(Value::as_object) else {
        return false;
    };
    !group.is_empty()
        && group.values().all(|arr| {
            arr.as_array().is_some_and(|entries| {
                entries.len() == 1
                    && (entries[0]["command"]
                        .as_str()
                        .is_some_and(|c| c.contains("aigit-agent"))
                        || entries[0]["hooks"].as_array().is_some_and(|cmds| {
                            cmds.len() == 1
                                && cmds[0]["command"]
                                    .as_str()
                                    .is_some_and(|c| c.contains("aigit-agent"))
                        }))
            })
        })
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
