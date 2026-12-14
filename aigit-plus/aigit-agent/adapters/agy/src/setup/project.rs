//! Project-level Antigravity (`agy`) plugin setup (`.agents/plugins/aigit-agent/`).
//!
//! Preserves extra user files and pre-existing identical files without claiming them;
//! backs up untracked unowned differing files/symlinks; refuses symlinks on parent
//! directories, git-tracked conflicts, duplicate standalone `hooks.json`, and
//! unmanaged legacy/manual `hooks.json` mentioning `aigit-agent`.

use super::global;
use super::package::{
    PLUGIN_NAME, PROJECT_REL, PROJECT_REL_PATTERN, Package, check_no_standalone_hooks, inner_rel,
    is_unowned_aigit_hooks, same_regular_file, target_rel,
};
use aigit_host_kit::setup::{Op, Report, Request};
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::owned::parents_real;
use aigit_setup::hosts::Host;
use aigit_setup::{exclude, owned};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn project_dir(repo_root: &Path) -> PathBuf {
    repo_root.join(".agents").join("plugins").join(PLUGIN_NAME)
}

fn project_dir_real(repo_root: &Path) -> bool {
    parents_real(repo_root, &format!("{PROJECT_REL}/x"))
}

struct DirInspection {
    project_complete: bool,
    project_partial: bool,
    has_removable: bool,
    target_error: Option<String>,
    tracked_conflict: Option<String>,
}

impl DirInspection {
    fn ready(&self, global_installed: bool) -> bool {
        self.target_error.is_none()
            && self.tracked_conflict.is_none()
            && (self.project_complete || (global_installed && !self.project_partial))
    }

    fn note(&self, global_installed: bool) -> &'static str {
        if self.target_error.is_some() {
            "目录含软链接或路径冲突"
        } else if self.tracked_conflict.is_some() {
            "已被 git 跟踪且内容与插件包不同"
        } else if self.project_complete {
            "project"
        } else if self.project_partial {
            "插件包缺失或已修改"
        } else if global_installed {
            "global"
        } else {
            "未接入"
        }
    }
}

pub(super) fn execute(request: &Request, package: &Package) -> Result<Report, String> {
    let remove = request.removing();
    let global = if !remove {
        global::probe_for_project(package, request.dirs.first().map(PathBuf::as_path))?
    } else {
        global::ProjectGlobalProbe { installed: false }
    };
    if request.dirs.is_empty() {
        return handle_empty_dirs(request, global.installed);
    }

    let before = inspect_all(request, package, remove)?;
    let affects: Vec<String> = request
        .dirs
        .iter()
        .map(|d| project_dir(d).display().to_string())
        .collect();
    let mut changed: Vec<bool> = before
        .iter()
        .map(|st| match request.op {
            Op::Check => false,
            Op::Plan | Op::Install => !st.ready(global.installed),
            Op::RemovePlan | Op::Remove => st.has_removable,
        })
        .collect();

    let mut message = String::from("Antigravity");
    let mut notices = Vec::new();
    let after = if request.writes() {
        apply_writes(
            request,
            package,
            &before,
            &mut changed,
            &mut message,
            &mut notices,
        )?
    } else {
        before
    };
    if !notices.is_empty() {
        if message == "Antigravity" {
            message = notices.join("；");
        } else {
            message = format!("{message}；{}", notices.join("；"));
        }
    }
    let items = build_items(request, &after, &changed, global.installed);
    Ok(Report {
        message,
        items,
        affects,
        notices: Vec::new(),
    })
}

fn handle_empty_dirs(request: &Request, global_installed: bool) -> Result<Report, String> {
    if request.removing() {
        return Ok(Report {
            message: "无工作目录".into(),
            items: Vec::new(),
            affects: Vec::new(),
            notices: Vec::new(),
        });
    }
    if global_installed {
        return Ok(Report {
            message: "Antigravity 已在用户全局接入".into(),
            items: Vec::new(),
            affects: Vec::new(),
            notices: Vec::new(),
        });
    }
    Err("裸仓库没有工作目录，无法安装项目级 agy 插件；请加 --global 或 --skip agent".into())
}

fn inspect_all(
    request: &Request,
    package: &Package,
    remove: bool,
) -> Result<Vec<DirInspection>, String> {
    let mut out = Vec::with_capacity(request.dirs.len());
    for dir in &request.dirs {
        let state = inspect_dir(dir, package, &request.op)?;
        if !remove && request.op != Op::Check {
            if let Some(err) = &state.target_error {
                return Err(err.clone());
            }
            if let Some(err) = &state.tracked_conflict {
                return Err(err.clone());
            }
        }
        out.push(state);
    }
    Ok(out)
}

fn inspect_dir(dir: &Path, package: &Package, op: &Op) -> Result<DirInspection, String> {
    let removing = matches!(op, Op::RemovePlan | Op::Remove);
    if !removing {
        check_no_standalone_hooks(&[
            dir.join(".agents").join("hooks.json"),
            dir.join(".gemini").join("hooks.json"),
        ])?;
    }
    let dst = project_dir(dir);
    let real = project_dir_real(dir);
    let target_error = if !real {
        Some(format!(
            "{PROJECT_REL} 或其上层目录是软链接，不往里写；请先处理"
        ))
    } else {
        package
            .files()
            .iter()
            .find_map(|(inner, _)| check_target(dir, &target_rel(inner)).err())
    };
    if real && !removing {
        let hooks_rel = target_rel("hooks.json");
        if !owned::is_owned(dir, &hooks_rel)
            && is_unowned_aigit_hooks(&dst.join("hooks.json"), package.hooks_bytes())
        {
            return Err(format!(
                "{}：检测到不受本程序管理的 {hooks_rel}（含旧入口或外部配置），保留原文件不自动接管；请核对后手动清理",
                dir.display()
            ));
        }
    }
    let project_complete = real && target_error.is_none() && package.matches_project_dir(dir, &dst);
    let project_partial = real && !project_complete && package.any_project_slot_occupied(&dst);
    let tracked = if real && (project_partial || matches!(op, Op::RemovePlan | Op::Remove)) {
        Some(owned::tracked_under(dir, PROJECT_REL).map_err(|e| e.message)?)
    } else {
        None
    };
    let tracked_conflict = if let Some(ref tracked) = tracked
        && project_partial
    {
        find_tracked_conflict(dir, package, tracked)
    } else {
        None
    };
    let has_removable = if let Some(ref tracked) = tracked
        && real
    {
        owned::host_files(dir, Host::Agy)
            .iter()
            .any(|rel| owned::removable(dir, rel, tracked))
    } else {
        false
    };
    Ok(DirInspection {
        project_complete,
        project_partial,
        has_removable,
        target_error,
        tracked_conflict,
    })
}

fn find_tracked_conflict(
    dir: &Path,
    package: &Package,
    tracked: &std::collections::HashSet<String>,
) -> Option<String> {
    for (inner, expected) in package.files() {
        let rel = target_rel(inner);
        if tracked.contains(&rel)
            && !owned::is_owned(dir, &rel)
            && !same_regular_file(&dir.join(&rel), expected)
        {
            return Some(format!(
                "{rel} 已被 git 跟踪且内容和插件包不同，不覆盖；请先处理这个文件"
            ));
        }
    }
    None
}

fn apply_writes(
    request: &Request,
    package: &Package,
    before: &[DirInspection],
    changed: &mut [bool],
    message: &mut String,
    notices: &mut Vec<String>,
) -> Result<Vec<DirInspection>, String> {
    let remove = request.removing();
    let needs_install = !remove && changed.iter().any(|&c| c);
    let any_project_present = before
        .iter()
        .any(|s| s.project_complete || s.project_partial);
    let protect = !remove && (needs_install || any_project_present);
    let ignored = protect && adjust_ignore(&request.dirs[0], true, message)?;

    for (idx, dir) in request.dirs.iter().enumerate() {
        if remove {
            let removal = remove_project(dir)?;
            changed[idx] = removal.changed;
            if !removal.kept.is_empty() {
                notices.push(format!("保留未认领文件：{}", removal.kept.join("、")));
            }
        } else if changed[idx] {
            let (wrote, backup_note) = sync_project(package, dir)?;
            changed[idx] = wrote;
            if let Some(note) = backup_note {
                notices.push(note);
            }
        } else {
            owned::refresh(dir).map_err(|e| e.message)?;
        }
    }
    if ignored || remove && adjust_ignore(&request.dirs[0], false, message)? {
        changed[0] = true;
    }
    inspect_all(request, package, remove)
}

fn build_items(
    request: &Request,
    after: &[DirInspection],
    changed: &[bool],
    global_installed: bool,
) -> Vec<Value> {
    let remove = request.removing();
    request
        .dirs
        .iter()
        .enumerate()
        .map(|(idx, dir)| {
            let st = &after[idx];
            let installed = if remove {
                st.has_removable
            } else {
                st.ready(global_installed)
            };
            let note = if remove {
                if installed { "project" } else { "未接入" }
            } else {
                st.note(global_installed)
            };
            json!({
                "dir": dir,
                "installed": installed,
                "changed": changed[idx],
                "message": note,
            })
        })
        .collect()
}

fn check_target(repo_root: &Path, rel: &str) -> Result<(), String> {
    if !parents_real(repo_root, rel) {
        return Err(format!("{rel} 的上层目录是软链接，不往里写；请先处理"));
    }
    if fs::symlink_metadata(repo_root.join(rel)).is_ok_and(|m| m.file_type().is_dir()) {
        return Err(format!("{rel} 是目录，挡住了插件文件，请先处理"));
    }
    Ok(())
}

fn sync_project(package: &Package, repo_root: &Path) -> Result<(bool, Option<String>), String> {
    let files = package.files();
    let targets: Vec<String> = files.iter().map(|(inner, _)| target_rel(inner)).collect();
    for rel in &targets {
        check_target(repo_root, rel)?;
    }
    let tracked = owned::tracked_under(repo_root, PROJECT_REL).map_err(|e| e.message)?;
    let mut base = owned::baseline(repo_root, &targets).map_err(|e| e.message)?;
    let mut backups = Vec::new();
    for (inner, expected) in &files {
        let rel = target_rel(inner);
        let path = repo_root.join(&rel);
        if fs::symlink_metadata(&path).is_err()
            || base.may_claim(&rel)
            || same_regular_file(&path, expected)
        {
            continue;
        }
        if tracked.contains(&rel) {
            return Err(format!(
                "{rel} 已被 git 跟踪且内容和插件包不同，不覆盖；请先处理这个文件"
            ));
        }
        backups.push(owned::backup(repo_root, &rel).map_err(|e| e.message)?);
        base.vacated(&rel);
    }
    let mut wrote = !backups.is_empty();
    for (inner, bytes) in &files {
        let rel = target_rel(inner);
        let to = repo_root.join(&rel);
        if !base.may_claim(&rel) || same_regular_file(&to, bytes) {
            continue;
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
        }
        fs::write(&to, bytes).map_err(|e| format!("写入 {} 失败：{e}", to.display()))?;
        wrote = true;
    }
    base.record(PROJECT_REL_PATTERN, |rel, bytes| {
        package.matches_file(inner_rel(rel), bytes)
    })
    .map_err(|e| e.message)?;
    if backups.is_empty() {
        return Ok((wrote, None));
    }
    let list: Vec<String> = backups.iter().map(|p| p.display().to_string()).collect();
    Ok((
        wrote,
        Some(format!(
            "插件目录里不能证明是本程序放的文件已挪到备份：{}",
            list.join("、")
        )),
    ))
}

#[derive(Default)]
struct ProjectRemoval {
    changed: bool,
    kept: Vec<String>,
}

fn remove_project(repo_root: &Path) -> Result<ProjectRemoval, String> {
    let dst = project_dir(repo_root);
    if fs::symlink_metadata(&dst).is_err() {
        return Ok(ProjectRemoval::default());
    }
    let mut out = ProjectRemoval::default();
    if !project_dir_real(repo_root) {
        out.kept.push(PROJECT_REL.to_string());
        return Ok(out);
    }
    let tracked = owned::tracked_under(repo_root, PROJECT_REL).map_err(|e| e.message)?;
    for rel in owned::host_files(repo_root, Host::Agy) {
        if owned::removable(repo_root, &rel, &tracked) {
            fs::remove_file(repo_root.join(&rel)).map_err(|e| format!("删除 {rel} 失败：{e}"))?;
            out.changed = true;
        } else {
            out.kept.push(rel);
        }
    }
    owned::refresh(repo_root).map_err(|e| e.message)?;
    remove_empty_tree(&dst);
    let mut dir = dst;
    while dir != repo_root && is_dir_empty(&dir) && fs::remove_dir(&dir).is_ok() {
        out.changed = true;
        match dir.parent() {
            Some(p) if p != repo_root => dir = p.to_path_buf(),
            _ => break,
        }
    }
    Ok(out)
}

fn remove_empty_tree(dir: &Path) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            remove_empty_tree(&entry.path());
            let _ = fs::remove_dir(entry.path());
        }
    }
}

fn is_dir_empty(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .is_some_and(|mut it| it.next().is_none())
}

fn adjust_ignore(dir: &Path, enable: bool, message: &mut String) -> Result<bool, String> {
    let git = Git::discover(dir, false).map_err(|e| e.message)?;
    let (changed, plan) = exclude::apply_with_roots(&git, Some(dir), |mut roots| {
        roots.retain(|root| root != PROJECT_REL_PATTERN);
        if enable {
            roots.push(PROJECT_REL_PATTERN.into());
        }
        roots
    })
    .map_err(|e| e.message)?;
    if let Some(note) = plan.note() {
        *message = note;
    }
    Ok(changed)
}
