//! 安全同步随包携带的全局 AI 技能目录（`skills/<name>/SKILL.md` 或 `skill/SKILL.md`）。
//!
//! 守住文件安全边界：不覆盖符号链接、非常规文件或用户手改过的同名技能；
//! 受管技能通过 `.aigit-managed` 内容摘要标记识别并原子替换。

use super::manifest::tree_sha256;
use aigit_core::platform;
use serde::Serialize;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MANAGED_MARKER: &str = ".aigit-managed";

#[derive(Clone, Debug, Serialize)]
pub struct SkillSyncEntry {
    pub name: String,
    pub target: PathBuf,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// 同步指定单元目录中的 `skills/`（多技能）或 `skill/`（单技能）到本机全部目标技能根目录。
pub fn sync_unit_skills(unit_id: &str, unit_dir: &Path, dry_run: bool) -> Vec<SkillSyncEntry> {
    let mut sources: Vec<(String, PathBuf)> = Vec::new();
    let multi = unit_dir.join("skills");
    if multi.is_dir()
        && let Ok(entries) = fs::read_dir(&multi)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir()
                && p.join("SKILL.md").is_file()
                && let Some(name) = entry.file_name().to_str()
            {
                sources.push((name.to_string(), p));
            }
        }
    }
    let single = unit_dir.join("skill");
    if single.is_dir() && single.join("SKILL.md").is_file() {
        let name = if unit_id == "core" {
            "aigit".to_string()
        } else {
            format!("aigit-{unit_id}")
        };
        sources.push((name, single));
    }
    if sources.is_empty() {
        return Vec::new();
    }
    sources.sort_by(|a, b| a.0.cmp(&b.0));

    let roots = target_roots();
    let mut results = Vec::new();
    for (name, src) in &sources {
        for root in &roots {
            results.push(sync_one(src, root, name, dry_run));
        }
    }
    results
}

pub fn target_roots() -> Vec<PathBuf> {
    if let Some(raw) = std::env::var_os("AIGIT_SKILLS_DIR").filter(|v| !v.is_empty()) {
        return vec![PathBuf::from(raw)];
    }
    let Some(home) = platform::home_dir() else {
        return Vec::new();
    };
    let mut roots = vec![home.join(".agents").join("skills")];
    let claude = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"));
    if claude.is_dir() {
        roots.push(claude.join("skills"));
    }
    let codex = std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    if codex.is_dir() {
        roots.push(codex.join("skills"));
    }
    roots
}

fn sync_one(src: &Path, dst_root: &Path, name: &str, dry_run: bool) -> SkillSyncEntry {
    let dst = dst_root.join(name);
    let skip = |reason: String| SkillSyncEntry {
        name: name.to_string(),
        target: dst.clone(),
        status: "skipped".into(),
        reason: Some(reason),
    };

    if dst_root.is_symlink() {
        return skip("技能根目录是符号链接，已保留".into());
    }
    if let Ok(meta) = fs::symlink_metadata(&dst) {
        if meta.file_type().is_symlink() {
            return skip("目标是符号链接，已保留".into());
        }
        if !meta.is_dir() {
            return skip("目标已存在且不是目录，已保留".into());
        }
        if has_special_entries(&dst) {
            return skip("目录含符号链接或非常规文件，已保留".into());
        }
    }

    let Ok(src_digest) = skill_digest(src) else {
        return skip("无法计算源技能摘要".into());
    };

    let existed = dst.is_dir();
    if existed {
        let Ok(cur_digest) = skill_digest(&dst) else {
            return skip("无法读取现有技能内容，已保留".into());
        };
        if cur_digest == src_digest {
            return SkillSyncEntry {
                name: name.to_string(),
                target: dst,
                status: "up_to_date".into(),
                reason: None,
            };
        }
        let recorded = fs::read_to_string(dst.join(MANAGED_MARKER))
            .ok()
            .map(|s| s.trim().to_string());
        if recorded.as_deref() != Some(cur_digest.as_str()) {
            return skip("检测到手改、额外文件或同名外来技能，已保留".into());
        }
    }

    if dry_run {
        return SkillSyncEntry {
            name: name.to_string(),
            target: dst,
            status: if existed {
                "would_update".into()
            } else {
                "would_install".into()
            },
            reason: None,
        };
    }

    if let Err(e) = replace_skill_dir(src, dst_root, name, &src_digest) {
        return skip(format!("写入技能目录失败：{e}"));
    }

    SkillSyncEntry {
        name: name.to_string(),
        target: dst,
        status: if existed {
            "updated".into()
        } else {
            "installed".into()
        },
        reason: None,
    }
}

fn replace_skill_dir(src: &Path, dst_root: &Path, name: &str, digest: &str) -> io::Result<()> {
    fs::create_dir_all(dst_root)?;
    let staging = tempfile::Builder::new()
        .prefix(".aigit-skill-")
        .tempdir_in(dst_root)?;
    let stage = staging.path().join("new");
    let backup = staging.path().join("old");
    let dst = dst_root.join(name);
    copy_dir_clean(src, &stage)?;
    fs::write(stage.join(MANAGED_MARKER), format!("{digest}\n"))?;

    if dst.is_dir() {
        if let Err(e) = fs::rename(&dst, &backup).and_then(|()| fs::rename(&stage, &dst)) {
            if backup.is_dir() && fs::rename(&backup, &dst).is_err() {
                let saved = staging.keep();
                return Err(io::Error::other(format!(
                    "{e}，原技能保存在 {}",
                    saved.display()
                )));
            }
            return Err(e);
        }
    } else {
        fs::rename(&stage, &dst)?;
    }
    Ok(())
}

fn copy_dir_clean(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == MANAGED_MARKER {
            continue;
        }
        let src_path = entry.path();
        let meta = fs::symlink_metadata(&src_path)?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let dst_path = dst.join(name);
        if meta.is_dir() {
            copy_dir_clean(&src_path, &dst_path)?;
        } else if meta.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

fn has_special_entries(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            return true;
        };
        if meta.file_type().is_symlink() {
            return true;
        }
        if meta.is_dir() {
            if has_special_entries(&path) {
                return true;
            }
        } else if !meta.is_file() {
            return true;
        }
    }
    false
}

/// 忽略 `.aigit-managed` 本身，计算技能目录的确定性内容摘要。
fn skill_digest(dir: &Path) -> io::Result<String> {
    if !dir.join(MANAGED_MARKER).exists() {
        return tree_sha256(dir);
    }
    let stage = tempfile::TempDir::new()?;
    copy_dir_clean(dir, stage.path())?;
    tree_sha256(stage.path())
}
