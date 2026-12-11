//! Obsolete format-1 hook/config cleanup and upgrade report formatting.
use aigit_core::Git;
use aigit_core::error::{Result, err};
use serde_json::{Value, json};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// The format this program writes; `aigit init --upgrade` brings 1 and 2 to it.
pub(super) const CURRENT: u64 = 3;

/// How to go back from format `from`; format 1 also had its command-line
/// marks moved into `cli/state.db`, so that file goes too.
pub(super) fn rollback_text(from: u64) -> String {
    let cli = if from == 1 {
        " 与 cli/state.db（命令行记号）"
    } else {
        ""
    };
    format!(
        "只在升级后还没有新的落地时才能退回。先停掉所有 aigit 相关程序，删掉数据目录下的 state.db-wal、state.db-shm{cli}，把 state.db.format{from} 拷回 state.db，再换回旧版程序。"
    )
}

const RETIRED_CONFIGS: &[(&str, &str, &str)] = &[
    (
        "aigit",
        "landHere",
        "多机同步已移出内核，本机中心始终在本机落地",
    ),
    (
        "aigit",
        "landingsFrom",
        "多机同步已移出内核，不再从远端引用认领落地",
    ),
];

const OLD_MOVED_HOOK: &str = "reference-transaction";
const OLD_MOVED_MARKER: &str = "# aigit-moved-hook";
const OLD_MOVED_CMD: &str = "main-hook --moved";
const OLD_MOVED_ORIG_PREFIX: &str = "reference-transaction.aigit-orig";

pub(super) fn replace_file(tmp: &Path, dst: &Path) -> Result<()> {
    if let Err(e) = fs::rename(tmp, dst) {
        if dst.exists() {
            fs::remove_file(dst)?;
            fs::rename(tmp, dst)?;
        } else {
            return Err(e.into());
        }
    }
    Ok(())
}

pub(super) enum MovedHook {
    Absent,
    Remove,
    RestoreOrig(String),
    Keep(String),
}

fn parse_chained_orig(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("orig=\"$hook_dir/\"")?;
        let name = rest.strip_prefix('\'').and_then(|s| s.strip_suffix('\''))?;
        let ok = !name.is_empty()
            && !name.contains(['/', '\\', '\0'])
            && !matches!(name, "." | "..")
            && name.starts_with(OLD_MOVED_ORIG_PREFIX);
        ok.then(|| name.to_string())
    })
}

pub(super) fn inspect_moved_hook(common: &Path, git: &Git) -> Result<MovedHook> {
    let hooks_dir = common.join("hooks");
    let hook_path = hooks_dir.join(OLD_MOVED_HOOK);
    let meta = match fs::symlink_metadata(&hook_path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(MovedHook::Absent),
        Err(e) => return Err(e.into()),
    };
    if meta.is_dir() {
        return Ok(MovedHook::Keep(format!(
            "{} 是目录，认不出是旧版 aigit 装的钩子，保留不动",
            hook_path.display()
        )));
    }
    let bytes = fs::read(&hook_path)?;
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(MovedHook::Keep(
            "hooks/reference-transaction 不是旧版 aigit 装的钩子，保留不动".into(),
        ));
    };
    if !(text.contains(OLD_MOVED_MARKER) && text.contains(OLD_MOVED_CMD)) {
        return Ok(MovedHook::Keep(
            "hooks/reference-transaction 不是旧版 aigit 装的钩子，保留不动".into(),
        ));
    }
    let chained = text.contains("orig=\"$hook_dir/\"")
        || git
            .config(aigit_core::git::MAIN_HOOK_CHAINED)?
            .is_some_and(|v| aigit_core::git::hook_is_chained(&v, OLD_MOVED_HOOK));
    if chained {
        return Ok(match parse_chained_orig(text) {
            Some(orig) if hooks_dir.join(&orig).is_file() => MovedHook::RestoreOrig(orig),
            _ => MovedHook::Keep(
                "hooks/reference-transaction 串联了原钩子但找不到备份文件，保留不动".into(),
            ),
        });
    }
    Ok(MovedHook::Remove)
}

pub(super) fn apply_moved_hook(common: &Path, action: &MovedHook, dry_run: bool) -> Result<String> {
    let (hooks_dir, verb) = (common.join("hooks"), if dry_run { "将" } else { "已" });
    let hook_path = hooks_dir.join(OLD_MOVED_HOOK);
    match action {
        MovedHook::Absent => Ok("没有旧的 reference-transaction 钩子".into()),
        MovedHook::Remove => {
            if !dry_run {
                fs::remove_file(&hook_path)?;
            }
            Ok(format!(
                "{verb}撤掉旧版 aigit 装的 hooks/reference-transaction 钩子"
            ))
        }
        MovedHook::RestoreOrig(orig) => {
            if !dry_run {
                replace_file(&hooks_dir.join(orig), &hook_path)?;
            }
            Ok(format!(
                "{verb}撤掉旧版 aigit 的 hooks/reference-transaction 并恢复原钩子 {orig}"
            ))
        }
        MovedHook::Keep(why) => Ok(why.clone()),
    }
}

pub(super) fn handle_retired_configs(
    git: &Git,
    dry_run: bool,
) -> Result<(Vec<String>, Vec<String>, String)> {
    let (mut removed, mut external, mut desc) = (Vec::new(), Vec::new(), Vec::new());
    for &(section, name, reason) in RETIRED_CONFIGS {
        let key = format!("{section}.{name}");
        let out = git.exec(&["config", "--local", "--get-all", "-z", &key], &[], None)?;
        let was_local = match out.code {
            0 => true,
            1 => false,
            _ => {
                return err(
                    "git",
                    format!("读取本地配置 {key} 失败：{}", out.stderr.trim()),
                );
            }
        };
        if was_local {
            if !dry_run {
                git.config_local_unset_all(&key, None)?;
            }
            removed.push(key.clone());
            desc.push(format!("{key}（{reason}）"));
        }
        if (!dry_run || !was_local) && git.config_is_set(&key)? {
            external.push(key);
        }
    }
    let detail = if desc.is_empty() {
        "没有需要清理的旧版废弃配置项".into()
    } else {
        format!(
            "{}从仓库配置删掉废弃项：{}",
            if dry_run { "将" } else { "已" },
            desc.join("、")
        )
    };
    Ok((removed, external, detail))
}

pub(super) struct UpgradeOutput<'a> {
    pub from: u64,
    pub dry_run: bool,
    pub steps: Vec<Value>,
    pub backup: Option<String>,
    pub removed: Vec<String>,
    pub unmapped: Vec<Value>,
    pub external: &'a [String],
    pub kernel: Option<Value>,
    pub init_val: Value,
    pub init_text: Option<String>,
}

pub(super) fn build_output(o: UpgradeOutput<'_>) -> (Value, String) {
    let (from, current) = (o.from, o.from == CURRENT);
    let mut lines = vec![match (current, o.dry_run) {
        (true, true) => format!("已经是格式 {CURRENT}，无需升级（--dry-run，未修改任何文件）。"),
        (true, false) => format!("已经是格式 {CURRENT}，按普通 aigit init 补齐检查。"),
        (_, true) => format!(
            "预演（--dry-run，未修改任何文件）：可将中心从格式 {from} 升级到格式 {CURRENT}："
        ),
        (_, false) => format!("已将中心从格式 {from} 升级到格式 {CURRENT}："),
    }];
    for s in &o.steps {
        let mark = if o.dry_run {
            "将执行"
        } else if s["done"] == true {
            "已完成"
        } else {
            "跳过"
        };
        lines.push(format!(
            "  - [{mark}] {}",
            s["detail"].as_str().unwrap_or("")
        ));
    }
    if !o.unmapped.is_empty() {
        lines.push(format!(
            "以下 {} 条旧队列记录已原样保留：",
            o.unmapped.len()
        ));
        for u in &o.unmapped {
            lines.push(format!(
                "  - 第 {} 号（{}，state={}，reason={}）：{}",
                u["entry"],
                u["kind"].as_str().unwrap_or(""),
                u["state"].as_str().unwrap_or(""),
                u["reason"].as_str().unwrap_or(""),
                u["note"].as_str().unwrap_or(""),
            ));
        }
    }
    if !o.external.is_empty() {
        lines.push(format!(
            "提示：以下废弃配置项设在仓库外（全局/系统配置），未自动改动：{}",
            o.external.join("、")
        ));
    }
    if let Some(b) = o.backup.as_deref() {
        lines.push(format!("留底文件：{b}"));
    }
    let rollback = (!current).then(|| rollback_text(from));
    if let Some(r) = &rollback {
        lines.push(format!("退回办法：{r}"));
    }
    if let Some(t) = o
        .init_text
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        lines.push(t.to_string());
    }
    let mut val = json!({
        "from": from, "to": CURRENT, "dry_run": o.dry_run, "already_current": current,
        "backup": o.backup, "steps": o.steps, "removed_configs": o.removed,
        "unmapped": o.unmapped, "rollback": rollback, "init": o.init_val,
    });
    if let Some(k) = o.kernel {
        val["kernel"] = k;
    }
    (val, lines.join("\n"))
}
