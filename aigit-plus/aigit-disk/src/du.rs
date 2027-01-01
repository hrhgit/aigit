//! `aigit disk du`：统计每个工作目录和中心数据目录的占用，复用 `sweep` 的同一套找、量、判断逻辑。

use crate::config::Config;
use crate::find::{self, WorktreeScan};
use crate::inuse::{self, Verdict};
use crate::measure::{self, MeasuredCache, TreeStats};
use crate::report::{CacheReport, fold};
use crate::space::SpaceTracker;
use crate::sweep;
use crate::trunk;
use crate::{Repo, Result, format_age, format_bytes, now};
use aigit_plugin_kit::fsutil::{DirMap, normalize_path};
use aigit_plugin_kit::{git, platform};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

struct GroupedCaches {
    cleanable_bytes: u64,
    total_caches: u64,
    wt_caches: HashMap<PathBuf, Vec<CacheReport>>,
    wt_cache_paths: HashMap<PathBuf, Vec<PathBuf>>,
    center_caches: Vec<CacheReport>,
    build_caches: Vec<CacheReport>,
}

fn group_evaluated(evaluated: Vec<(MeasuredCache, Verdict)>) -> GroupedCaches {
    let mut g = GroupedCaches {
        cleanable_bytes: 0,
        total_caches: 0,
        wt_caches: HashMap::new(),
        wt_cache_paths: HashMap::new(),
        center_caches: Vec::new(),
        build_caches: Vec::new(),
    };
    for (m, v) in evaluated {
        g.total_caches = g.total_caches.saturating_add(m.bytes);
        if v.is_clean() {
            g.cleanable_bytes = g.cleanable_bytes.saturating_add(m.bytes);
        }
        let report = CacheReport::from_measured(&m, &v);
        match &m.candidate.scope {
            find::CacheScope::Worktree(wt) => {
                let key = normalize_path(wt);
                g.wt_cache_paths
                    .entry(key.clone())
                    .or_default()
                    .push(m.candidate.path.clone());
                g.wt_caches.entry(key).or_default().push(report);
            }
            find::CacheScope::Center { .. } => g.center_caches.push(report),
            find::CacheScope::Build { .. } => g.build_caches.push(report),
        }
    }
    g.center_caches.sort_by(|a, b| a.path.cmp(&b.path));
    g.build_caches.sort_by(|a, b| a.path.cmp(&b.path));
    g
}

struct DirTotals {
    tracked: u64,
    generated: u64,
    ignored: u64,
    untracked: u64,
}

fn build_dir_row(
    repo: &Repo,
    wt: &WorktreeScan,
    main_commit: Option<&str>,
    changes_by_dir: &DirMap<Option<String>>,
    held_map: &DirMap<bool>,
    caches: Vec<CacheReport>,
    cache_paths: &[PathBuf],
) -> Result<(Value, DirTotals)> {
    let change = changes_by_dir.get(&wt.path).cloned().flatten();
    let held = held_map.get(&wt.path).copied().unwrap_or(false);
    let clean = trunk::is_worktree_clean(&wt.path)?;
    let in_trunk = trunk::is_content_in_trunk(repo, &wt.path, main_commit)?;
    let tracked = measure_tracked(&wt.path)?;
    let (generated, generated_entries) = measure_generated(wt, cache_paths);
    let mut exclude_for_ignored: Vec<PathBuf> =
        Vec::with_capacity(cache_paths.len() + wt.generated.len());
    exclude_for_ignored.extend_from_slice(cache_paths);
    exclude_for_ignored.extend(wt.generated.iter().map(|g| g.abs.clone()));
    let (ignored, ignored_top) = measure_ignored(wt, &exclude_for_ignored);
    let untracked = measure_untracked(&wt.path)?;

    let row = json!({
        "dir": wt.path.to_string_lossy(),
        "branch": wt.branch,
        "change": change,
        "held": held,
        "clean": clean,
        "in_trunk": in_trunk,
        "tracked": {"bytes": tracked.bytes, "files": tracked.files},
        "caches": caches,
        "generated": {
            "bytes": generated.bytes,
            "files": generated.files,
            "entries": generated_entries,
        },
        "ignored": {
            "bytes": ignored.bytes,
            "files": ignored.files,
            "top": ignored_top,
        },
        "untracked": {"bytes": untracked.bytes, "files": untracked.files},
    });
    Ok((
        row,
        DirTotals {
            tracked: tracked.bytes,
            generated: generated.bytes,
            ignored: ignored.bytes,
            untracked: untracked.bytes,
        },
    ))
}

fn measure_all_caches(
    discover: &find::DiscoverResult,
    scan: &mut crate::project::Scan,
) -> Result<(DirMap<bool>, Vec<MeasuredCache>)> {
    let mut held_map: DirMap<bool> = DirMap::new();
    let mut all_measured: Vec<MeasuredCache> = Vec::new();
    for wt in &discover.worktrees {
        if !wt.locked && wt.declaration_error.is_none() {
            held_map.insert(wt.path.clone(), inuse::is_worktree_held(&wt.path)?);
        }
        for c in &wt.caches {
            if let Some(m) = measure::measure_totals(c.clone(), Some(scan)) {
                all_measured.push(m);
            }
        }
    }
    for c in &discover.center_caches {
        if let Some(m) = measure::measure_totals(c.clone(), Some(scan)) {
            all_measured.push(m);
        }
    }
    Ok((held_map, all_measured))
}

/// 收集 `aigit disk du --json` 的完整报告。
pub fn collect(repo: &Repo) -> Result<Value> {
    let cfg = Config::load(repo)?;
    let mut scan = crate::project::Scan::for_du();
    let discover = find::discover(repo, &cfg, true, Some(&mut scan))?;
    let changes_by_dir = trunk::query_aigit_changes(repo)?;
    let main_commit = repo.main_commit()?;
    let (held_map, all_measured) = measure_all_caches(&discover, &mut scan)?;

    let mut tracker = SpaceTracker::new(true);
    for wt in &discover.worktrees {
        tracker.register_path(&wt.path);
    }
    if repo.data_dir.is_dir() {
        tracker.register_path(&repo.data_dir);
    }
    for m in &all_measured {
        tracker.register_cache(m);
    }
    tracker.register_path(&repo.common_dir);
    let fs_before = tracker.snapshots(&cfg);
    let usage = scan.finish(
        repo,
        discover.worktrees.iter().map(|wt| &wt.path),
        all_measured.iter().map(|m| &m.candidate.path),
    )?;
    let project = crate::project::report(Some(usage.bytes), cfg.max_project_size);
    let center_bytes = usage.center_bytes;
    tracker.project = Some(usage);
    tracker.build_goal = crate::budget::goal(
        repo,
        &cfg,
        crate::budget::read(&repo.state_dir)?.as_ref(),
        tracker.project.as_ref(),
        all_measured.iter(),
    );

    let evaluated = sweep::evaluate_plan(all_measured, &cfg, &held_map, &mut tracker, now());
    let mut grouped = group_evaluated(evaluated);

    let (mut total_tracked, mut total_generated, mut total_ignored, mut total_untracked) =
        (0u64, 0u64, 0u64, 0u64);
    let mut dir_rows: Vec<Value> = Vec::with_capacity(discover.worktrees.len());
    for wt in &discover.worktrees {
        let key = normalize_path(&wt.path);
        let mut caches = grouped.wt_caches.remove(&key).unwrap_or_default();
        caches.sort_by(|a, b| a.path.cmp(&b.path));
        let cache_paths = grouped.wt_cache_paths.remove(&key).unwrap_or_default();
        let (row, dt) = build_dir_row(
            repo,
            wt,
            main_commit.as_deref(),
            &changes_by_dir,
            &held_map,
            caches,
            &cache_paths,
        )?;
        total_tracked = total_tracked.saturating_add(dt.tracked);
        total_generated = total_generated.saturating_add(dt.generated);
        total_ignored = total_ignored.saturating_add(dt.ignored);
        total_untracked = total_untracked.saturating_add(dt.untracked);
        dir_rows.push(row);
    }

    let center_bytes = center_bytes.unwrap_or_else(|| {
        if repo.data_dir.is_dir() {
            measure::measure_path_excluding(&repo.data_dir, &[]).bytes
        } else {
            0
        }
    });
    let filesystems: Vec<Value> = fs_before
        .iter()
        .map(|f| {
            json!({
                "path": f.path.to_string_lossy(),
                "total": f.total,
                "free": f.free,
                "tight": f.tight,
            })
        })
        .collect();
    let mut notes = build_notes(
        platform::is_wsl(),
        cfg.max_size.is_some() || cfg.max_project_size.is_some(),
    );
    notes.extend(discover.worktrees.iter().filter_map(|wt| {
        wt.declaration_error
            .as_ref()
            .map(|error| format!("{}：{error}", wt.path.display()))
    }));

    Ok(json!({
        "ok": true,
        "project": project,
        "dirs": dir_rows,
        "build": {
            "dir": crate::build::root(&repo.common_dir),
            "bytes": grouped.build_caches.iter().map(|c| c.bytes).sum::<u64>(),
            "caches": grouped.build_caches,
        },
        "center": {
            "dir": repo.data_dir.to_string_lossy(),
            "bytes": center_bytes,
            "caches": grouped.center_caches,
        },
        "filesystems": filesystems,
        "totals": {
            "tracked": total_tracked,
            "caches": grouped.total_caches,
            "generated": total_generated,
            "ignored": total_ignored,
            "untracked": total_untracked,
            "cleanable": grouped.cleanable_bytes,
        },
        "skipped_procs": null,
        "notes": notes,
    }))
}

fn build_notes(is_wsl: bool, has_max_size: bool) -> Vec<String> {
    if !is_wsl || has_max_size {
        return Vec::new();
    }
    vec!["当前运行在 WSL 中且未设 aigit-disk.maxSize：虚拟盘看到的剩余空间可能大于宿主机实际剩余，建议设置 aigit-disk.maxSize".into()]
}

fn measure_tracked(wt: &Path) -> Result<TreeStats> {
    let mut cmd = git::command(wt);
    cmd.args(["ls-files", "-z"]);
    let out =
        git::output(&mut cmd, None)?.checked(|| format!("git -C {} ls-files -z", wt.display()))?;
    Ok(measure::measure_rel_files(wt, &out.records()))
}

fn measure_untracked(wt: &Path) -> Result<TreeStats> {
    let mut cmd = git::command(wt);
    cmd.args(["ls-files", "--others", "--exclude-standard", "-z"]);
    let out = git::output(&mut cmd, None)?.checked(|| {
        format!(
            "git -C {} ls-files --others --exclude-standard -z",
            wt.display()
        )
    })?;
    Ok(measure::measure_rel_files(wt, &out.records()))
}

fn measure_generated(wt: &WorktreeScan, cache_paths: &[PathBuf]) -> (TreeStats, Vec<Value>) {
    let mut total = TreeStats::default();
    let mut entries: Vec<Value> = Vec::with_capacity(wt.generated.len());
    for g in &wt.generated {
        let st = measure::measure_path_excluding(&g.abs, cache_paths);
        total.bytes = total.bytes.saturating_add(st.bytes);
        total.files = total.files.saturating_add(st.files);
        entries.push(json!({
            "path": g.abs.to_string_lossy(),
            "bytes": st.bytes,
            "files": st.files,
            "pattern": g.pattern,
        }));
    }
    (total, entries)
}

fn measure_ignored(wt: &WorktreeScan, exclude_paths: &[PathBuf]) -> (TreeStats, Vec<Value>) {
    let mut total = TreeStats::default();
    let mut per_entry: Vec<(String, u64)> = Vec::new();
    for entry in &wt.ignored_entries {
        if exclude_paths.iter().any(|ex| ex == &entry.abs) {
            continue;
        }
        let st = measure::measure_path_excluding(&entry.abs, exclude_paths);
        if st.files == 0 && st.bytes == 0 && entry.is_dir {
            // 若该被忽略目录里的所有文件都在子缓存或子生成物里，则不再算入“其它被忽略的”。
            let has_nested_excluded = exclude_paths.iter().any(|ex| ex.starts_with(&entry.abs));
            if has_nested_excluded {
                continue;
            }
        }
        total.bytes = total.bytes.saturating_add(st.bytes);
        total.files = total.files.saturating_add(st.files);
        per_entry.push((entry.abs.to_string_lossy().into_owned(), st.bytes));
    }
    per_entry.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    per_entry.truncate(5);
    let top = per_entry
        .into_iter()
        .map(|(path, bytes)| json!({"path": path, "bytes": bytes}))
        .collect();
    (total, top)
}

/// 渲染给人看的 `du` 文字版。
pub fn render(json: &Value) -> String {
    let now_secs = now();
    let mut lines = Vec::new();

    lines.extend(crate::project::render(&json["project"]));
    if let Some(dirs) = json["dirs"].as_array() {
        for d in dirs {
            render_dir_row(d, now_secs, &mut lines);
        }
    }

    let center_dir = json["center"]["dir"].as_str().unwrap_or("");
    let center_bytes = json["center"]["bytes"].as_u64().unwrap_or(0);
    let center_caches = json["center"]["caches"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    lines.push(format!(
        "中心数据目录 {center_dir}：共 {}（{} 块缓存）",
        format_bytes(center_bytes),
        center_caches.len()
    ));
    for group in fold(center_caches, |c| {
        Some((c["owner"].as_str()?, c["reason"].as_str()))
    }) {
        lines.push(render_cache_line(&group, now_secs));
    }
    if let Some(builds) = json["build"]["caches"].as_array().filter(|v| !v.is_empty()) {
        lines.push(format!(
            "共享编译结果 {} 份，共 {}",
            builds.len(),
            format_bytes(json["build"]["bytes"].as_u64().unwrap_or(0))
        ));
    }

    let t = &json["totals"];
    lines.push(format!(
        "合计：检出 {}，缓存 {}（可清 {}），生成物 {}，其它忽略 {}，未跟踪 {}",
        format_bytes(t["tracked"].as_u64().unwrap_or(0)),
        format_bytes(t["caches"].as_u64().unwrap_or(0)),
        format_bytes(t["cleanable"].as_u64().unwrap_or(0)),
        format_bytes(t["generated"].as_u64().unwrap_or(0)),
        format_bytes(t["ignored"].as_u64().unwrap_or(0)),
        format_bytes(t["untracked"].as_u64().unwrap_or(0)),
    ));

    if let Some(fss) = json["filesystems"].as_array() {
        for f in fss {
            let path = f["path"].as_str().unwrap_or("");
            let free = f["free"].as_u64().unwrap_or(0);
            let total = f["total"].as_u64().unwrap_or(0);
            let tight = if f["tight"] == true { " [紧]" } else { "" };
            lines.push(format!(
                "文件系统 {path}：剩 {} / 共 {}{tight}",
                format_bytes(free),
                format_bytes(total)
            ));
        }
    }

    for note in json["notes"].as_array().into_iter().flatten() {
        lines.push(format!("提示：{}", note.as_str().unwrap_or("")));
    }

    lines.join("\n")
}

fn render_dir_row(d: &Value, now_secs: i64, lines: &mut Vec<String>) {
    let dir = d["dir"].as_str().unwrap_or("");
    let branch = d["branch"].as_str().unwrap_or("(游离)");
    let tracked = d["tracked"]["bytes"].as_u64().unwrap_or(0);
    let generated = d["generated"]["bytes"].as_u64().unwrap_or(0);
    let ignored = d["ignored"]["bytes"].as_u64().unwrap_or(0);
    let untracked = d["untracked"]["bytes"].as_u64().unwrap_or(0);
    let caches = d["caches"].as_array().map_or(&[][..], Vec::as_slice);
    let cache_sum: u64 = caches
        .iter()
        .map(|c| c["bytes"].as_u64().unwrap_or(0))
        .sum();

    let mut flags = Vec::new();
    if d["held"] == true {
        flags.push("占位中");
    }
    if d["change"].is_string() {
        flags.push("有改动");
    }
    if d["clean"] == false {
        flags.push("未提交");
    }
    if d["in_trunk"] == true {
        flags.push("已在主干");
    }
    let flag_str = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join("、"))
    };
    lines.push(format!(
        "{dir} ({branch}){flag_str}：检出 {}，缓存 {}，生成物 {}，其它忽略 {}，未跟踪 {}",
        format_bytes(tracked),
        format_bytes(cache_sum),
        format_bytes(generated),
        format_bytes(ignored),
        format_bytes(untracked),
    ));
    for c in caches {
        lines.push(render_cache_line(&[c], now_secs));
    }
}

/// 一组缓存的一行。多于一块时是中心里同一插件、同一结论的，给块数和合计。
fn render_cache_line(group: &[&Value], now_secs: i64) -> String {
    let c = group[0];
    let path = match group.len() {
        1 => c["path"].as_str().unwrap_or("").to_string(),
        n => format!("{}（{n} 块）", c["owner"].as_str().unwrap_or("")),
    };
    let bytes = group.iter().filter_map(|c| c["bytes"].as_u64()).sum();
    let written = group.iter().filter_map(|c| c["written"].as_i64()).max();
    let verdict = c["verdict"].as_str().unwrap_or("keep");
    let reason = c["reason"].as_str();
    let action = if verdict == Verdict::Clean.verdict_str() {
        "可清".to_string()
    } else {
        format!("留（{}）", inuse::describe_reason(reason))
    };
    format!(
        "  缓存 {path}：{}，{}，{action}",
        format_bytes(bytes),
        format_age(now_secs, written.unwrap_or(0)),
    )
}

#[cfg(test)]
mod tests {
    use super::build_notes;

    #[test]
    fn notes_report_wsl_without_max_size() {
        let notes = build_notes(true, false);
        assert!(notes.len() == 1 && notes[0].contains("WSL") && notes[0].contains("maxSize"));
        assert!(build_notes(true, true).is_empty() && build_notes(false, false).is_empty());
    }
}
