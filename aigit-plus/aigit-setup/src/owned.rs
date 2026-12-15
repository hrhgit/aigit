//! 核对并维护各工作目录的生成物清单（`aigit_plugin_kit::owned`）。
//!
//! 默认安装只在从零创建当刻认领文件（见 `aigit_host_kit::setup::baseline_owned`），重跑与 `--check`
//! 仅按本地清单与摘要核对（与 `aigit-disk` 一致，不跨作用域查宿主配置），去掉不再相符的条目。
//! 显式运行 `aigit setup --repair` 时，仅把未跟踪、路径真实、且内容完全属于纯插件结构的宿主文件
//! 补记进本程序清单；任何含用户键、额外文件、软链接或别家 owner 的文件一律不动。

use crate::Result;
use crate::hosts::Host;
use aigit_host_kit::setup as host_setup;
use aigit_plugin_kit::owned::{self, FileState, Manifest, OwnedFile, Proof};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub use aigit_host_kit::setup::Baseline;

/// 写进清单的 `owner`。
pub const OWNER: &str = host_setup::SETUP_OWNER;

const CLAUDE_SETTINGS: &str = ".claude/settings.json";
const AGY_ROOT: &str = ".agents/plugins/aigit-agent/";
const AGY_PLUGIN_FILES: &[&str] = &[
    ".agents/plugins/aigit-agent/plugin.json",
    ".agents/plugins/aigit-agent/hooks.json",
    ".agents/plugins/aigit-agent/README.md",
    ".agents/plugins/aigit-agent/assets/logo.svg",
];

/// 一个没被认领的宿主文件及原因（只列路径，不带内容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unclaimed {
    pub path: String,
    /// `unrecorded` | `changed` | `not_file` | `other_owner`。
    pub why: &'static str,
}

/// 核对一个工作目录清单的结果。
#[derive(Debug, Clone, Default)]
pub struct Claims {
    /// 本程序名下仍然相符的条目。
    pub files: Vec<OwnedFile>,
    pub unclaimed: Vec<Unclaimed>,
    /// 本程序名下有不再相符的条目要去掉（需要写清单）。
    pub changed: bool,
}

/// 只读核对：清单里本程序记的条目哪些还相符，宿主路径下哪些文件不归本程序（不新增认领）。
pub fn compute(wt: &Path) -> Claims {
    compute_with(wt, owned::load_bound(wt).as_ref())
}

fn compute_with(wt: &Path, manifest: Option<&Manifest>) -> Claims {
    let mut mine: Vec<OwnedFile> = manifest
        .map(|m| {
            m.files
                .iter()
                .filter(|f| f.owner == OWNER)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    mine.sort_by(|a, b| a.path.cmp(&b.path));
    let mut claims = Claims::default();
    for host in Host::ALL {
        for rel in host_files(wt, host) {
            match proof(manifest, wt, &rel) {
                Ok(rec) => claims.files.push(rec),
                Err(why) => claims.unclaimed.push(Unclaimed { path: rel, why }),
            }
        }
    }
    claims.files.sort_by(|a, b| a.path.cmp(&b.path));
    claims.changed = mine != claims.files;
    claims
}

/// 核对并写回清单（只去掉不再相符的条目）；`changed` 表示确实改了盘上的清单。
pub fn refresh(wt: &Path) -> Result<Claims> {
    let (changed, mut claims) = owned::update(wt, OWNER, |manifest, mine| {
        let claims = compute_with(wt, manifest);
        if claims.changed {
            *mine = claims.files.clone();
        }
        Ok(claims)
    })?;
    claims.changed = changed;
    Ok(claims)
}

/// 记下 `rels` 现在的底子（委托给 `aigit_host_kit::setup::baseline_owned`）。
pub fn baseline(wt: &Path, rels: &[String]) -> Result<Baseline> {
    host_setup::baseline_owned(wt, rels)
}

/// 这个文件此刻能不能当成本程序的东西删掉：未被 git 跟踪，清单里本程序记过、类型和内容都没变。
pub fn removable(wt: &Path, rel: &str, tracked: &HashSet<String>) -> bool {
    host_setup::removable_owned(wt, rel, tracked)
}

/// 清单里本程序记过 `rel`，它现在仍是同样内容的普通文件。
pub fn is_owned(wt: &Path, rel: &str) -> bool {
    host_setup::is_setup_owned(wt, rel)
}

/// `rel` 下被 git 跟踪的文件（相对工作目录根）。
pub fn tracked_under(wt: &Path, rel: &str) -> Result<HashSet<String>> {
    host_setup::tracked_under(wt, rel)
}

/// 把一个不能证明归属、却挡在安装路径上的文件挪到 `<数据目录>/setup/backup/` 下，返回新位置。
pub fn backup(wt: &Path, rel: &str) -> Result<PathBuf> {
    host_setup::backup_unowned(wt, rel)
}

/// 宿主在工作目录里可能放下的文件（相对路径，`/` 分隔）。
pub fn host_files(wt: &Path, host: Host) -> Vec<String> {
    let Some(pattern) = host.generated_pattern() else {
        return Vec::new();
    };
    host_setup::walk_host_files(wt, pattern)
}

/// 工作目录里还留着哪些宿主的项目级生成物（不论宿主程序在不在）。
pub fn hosts_on_disk(wt: &Path) -> Vec<Host> {
    Host::ALL
        .into_iter()
        .filter(|h| !host_files(wt, *h).is_empty())
        .collect()
}

/// 只读规划 `aigit setup --repair` 可补认领的纯插件生成物（返回 `(rel, root)` 列表）。
pub fn plan_repair(wt: &Path) -> Result<Vec<(String, String)>> {
    let manifest = owned::load_bound(wt);
    collect_adoptable(wt, manifest.as_ref())
}

/// 执行 `aigit setup --repair`：刷新失效条目，并把纯插件、未跟踪的宿主文件补记进清单。
pub fn repair(wt: &Path) -> Result<(Claims, Vec<String>)> {
    let (changed, (mut claims, adopted)) = owned::update(wt, OWNER, |manifest, mine| {
        let mut claims = compute_with(wt, manifest);
        let candidates = collect_adoptable(wt, manifest)?;
        let mut adopted = Vec::new();
        for (rel, root) in candidates {
            let FileState::File(digest) = owned::probe(wt, &rel) else {
                continue;
            };
            claims.files.push(OwnedFile {
                path: rel.clone(),
                kind: "file".into(),
                digest,
                root,
                owner: OWNER.into(),
            });
            claims.unclaimed.retain(|u| u.path != rel);
            adopted.push(rel);
        }
        claims.files.sort_by(|a, b| a.path.cmp(&b.path));
        if claims.changed || !adopted.is_empty() {
            *mine = claims.files.clone();
        }
        Ok((claims, adopted))
    })?;
    claims.changed = changed;
    Ok((claims, adopted))
}

fn collect_adoptable(wt: &Path, manifest: Option<&Manifest>) -> Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    if can_adopt_slot(wt, manifest, CLAUDE_SETTINGS)
        && tracked_under(wt, CLAUDE_SETTINGS)?.is_empty()
        && is_pure_claude_settings(&wt.join(CLAUDE_SETTINGS))
    {
        out.push((CLAUDE_SETTINGS.into(), CLAUDE_SETTINGS.into()));
    }
    let agy_dir = wt.join(".agents/plugins/aigit-agent");
    if owned::parents_real(wt, ".agents/plugins/aigit-agent/x") && agy_dir.is_dir() {
        let tracked = tracked_under(wt, ".agents/plugins/aigit-agent")?;
        if is_pure_agy_dir(&agy_dir) {
            for &rel in AGY_PLUGIN_FILES {
                if !tracked.contains(rel) && can_adopt_slot(wt, manifest, rel) {
                    out.push((rel.into(), AGY_ROOT.into()));
                }
            }
        }
    }
    Ok(out)
}

fn can_adopt_slot(wt: &Path, manifest: Option<&Manifest>, rel: &str) -> bool {
    let rec = manifest.and_then(|m| m.get(rel));
    if rec.is_some_and(|r| r.owner != OWNER) {
        return false;
    }
    matches!(
        Proof::check(wt, rel, rec),
        Proof::Unrecorded | Proof::Changed
    )
}

fn is_pure_claude_settings(path: &Path) -> bool {
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let allowed = ["$schema", "enabledPlugins", "extraKnownMarketplaces"];
    if !map.contains_key("enabledPlugins") || map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return false;
    }
    if let Some(schema) = map.get("$schema")
        && !schema.is_string()
    {
        return false;
    }
    let Some(enabled) = map.get("enabledPlugins").and_then(Value::as_object) else {
        return false;
    };
    if enabled.is_empty()
        || !enabled.iter().all(|(k, v)| {
            (k == "aigit-agent@aigit" || k == "aigit-agent") && v == &Value::Bool(true)
        })
    {
        return false;
    }
    if let Some(markets) = map.get("extraKnownMarketplaces") {
        let Some(m) = markets.as_object() else {
            return false;
        };
        if m.len() != 1 {
            return false;
        }
        let Some(entry) = m.get("aigit").and_then(|v| v.get("source")) else {
            return false;
        };
        let is_local_aigit = entry["source"].as_str() == Some("directory")
            && entry["path"].as_str().is_some_and(|p| {
                Path::new(p).file_name().and_then(|n| n.to_str()) == Some("aigit-marketplace")
            });
        if !is_local_aigit {
            return false;
        }
    }
    true
}

fn is_pure_agy_dir(dir: &Path) -> bool {
    let Ok(plugin_bytes) = fs::read(dir.join("plugin.json")) else {
        return false;
    };
    let Ok(plugin_doc) = serde_json::from_slice::<Value>(&plugin_bytes) else {
        return false;
    };
    if plugin_doc["name"].as_str() != Some("aigit-agent") {
        return false;
    }
    let hooks_path = dir.join("hooks.json");
    if hooks_path.exists() {
        let Ok(hooks_bytes) = fs::read(&hooks_path) else {
            return false;
        };
        let Ok(Value::Object(top)) = serde_json::from_slice::<Value>(&hooks_bytes) else {
            return false;
        };
        if top.len() != 1 || !top.contains_key("aigit") {
            return false;
        }
        let Some(group) = top["aigit"].as_object() else {
            return false;
        };
        if !group.values().all(is_aigit_hook_entries) {
            return false;
        }
    }
    true
}

fn is_aigit_hook_entries(v: &Value) -> bool {
    let Some(arr) = v.as_array() else {
        return false;
    };
    arr.iter().all(|entry| {
        if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
            return cmd.contains("aigit-agent");
        }
        entry
            .get("hooks")
            .and_then(Value::as_array)
            .is_some_and(|hs| {
                hs.iter().all(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains("aigit-agent"))
                })
            })
    })
}

/// 对照清单：本程序记过、仍是同样内容的普通文件给出那条记录，否则给出原因。
fn proof(
    manifest: Option<&Manifest>,
    wt: &Path,
    rel: &str,
) -> std::result::Result<OwnedFile, &'static str> {
    let rec = manifest.and_then(|m| m.get(rel));
    let mine = rec.filter(|r| r.owner == OWNER);
    match Proof::check(wt, rel, mine) {
        Proof::Missing => Err("unrecorded"),
        Proof::Unrecorded if rec.is_some() => Err("other_owner"),
        Proof::Owned => mine.cloned().ok_or("unrecorded"),
        reason => Err(reason.as_str()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_owner_keeps_the_path_even_when_missing_or_changed() {
        let dir = std::env::temp_dir().join(format!("aigit-setup-other-{}", std::process::id()));
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(dir.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        let rel = "settings.json";
        let rec = OwnedFile {
            owner: "other".into(),
            path: rel.into(),
            root: rel.into(),
            kind: "file".into(),
            digest: owned::bytes_digest(b"original"),
        };
        owned::save(&dir, "other", vec![rec]).unwrap();
        let m = owned::load_bound(&dir).unwrap();
        let check = |reason| {
            assert_eq!(proof(Some(&m), &dir, rel), Err(reason));
            assert!(!baseline(&dir, &[rel.to_owned()]).unwrap().may_claim(rel));
        };
        check("unrecorded");
        fs::write(dir.join(rel), b"original").unwrap();
        check("other_owner");
        fs::write(dir.join(rel), b"edited").unwrap();
        check("other_owner");
        fs::remove_file(dir.join(rel)).unwrap();
        fs::create_dir(dir.join(rel)).unwrap();
        check("not_file");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pure_claude_settings_guard_rejects_user_keys_and_foreign_market() {
        let dir = std::env::temp_dir().join(format!("aigit-setup-pure-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("settings.json");

        fs::write(&p, r#"{"enabledPlugins":{"aigit-agent@aigit":true}}"#).unwrap();
        assert!(is_pure_claude_settings(&p));

        fs::write(
            &p,
            r#"{"enabledPlugins":{"aigit-agent@aigit":true},"model":"claude-3"}"#,
        )
        .unwrap();
        assert!(!is_pure_claude_settings(&p));

        fs::write(
            &p,
            r#"{"enabledPlugins":{"aigit-agent@aigit":true,"other":true}}"#,
        )
        .unwrap();
        assert!(!is_pure_claude_settings(&p));

        fs::write(
            &p,
            r#"{"enabledPlugins":{"aigit-agent@aigit":true},"extraKnownMarketplaces":{"aigit":{"source":{"source":"directory","path":"/tmp/other-market"}}}}"#,
        )
        .unwrap();
        assert!(!is_pure_claude_settings(&p));

        fs::write(
            &p,
            r#"{"enabledPlugins":{"aigit-agent@aigit":true},"extraKnownMarketplaces":{"aigit":{"source":{"source":"directory","path":"/home/u/.claude/aigit-marketplace"}}}}"#,
        )
        .unwrap();
        assert!(is_pure_claude_settings(&p));

        fs::remove_dir_all(dir).unwrap();
    }
}
