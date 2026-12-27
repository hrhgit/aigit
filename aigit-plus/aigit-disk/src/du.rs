//! `aigit disk du`：统计每个工作目录和中心数据目录的占用，复用 `sweep` 的同一套找、量、判断逻辑。

use crate::config::Config;
use crate::find::{self, WorktreeScan};
use crate::inuse::{self, Verdict};
use crate::measure::{self, MeasuredCache, TreeStats};
use crate::report::CacheReport;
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
}

fn group_evaluated(evaluated: Vec<(MeasuredCache, Verdict)>) -> GroupedCaches {
    let mut g = GroupedCaches {
        cleanable_bytes: 0,
        total_caches: 0,
        wt_caches: HashMap::new(),
        wt_cache_paths: HashMap::new(),
        center_caches: Vec::new(),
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
        }
    }
    g.center_caches.sort_by(|a, b| a.path.cmp(&b.path));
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
) -> Result<(DirMap<bool>, Vec<MeasuredCache>)> {
    let mut held_map: DirMap<bool> = DirMap::new();
    let mut all_measured: Vec<MeasuredCache> = Vec::new();
    for wt in &discover.worktrees {
        if !wt.locked && wt.declaration_error.is_none() {
            held_map.insert(wt.path.clone(), inuse::is_worktree_held(&wt.path)?);
        }
        for c in &wt.caches {
            if let Some(m) = measure::measure_cache(c.clone()) {
                all_measured.push(m);
            }
        }
    }
    for c in &discover.center_caches {
        if let Some(m) = measure::measure_cache(c.clone()) {
            all_measured.push(m);
        }
    }
    Ok((held_map, all_measured))
}

/// 单条 `du` 提示，结构化区分是否仅在 `--verbose` 文本输出中显示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuNote {
    pub text: String,
    pub verbose_only: bool,
}

/// `aigit disk du` 收集到的完整报告（JSON 数据与结构化提示）。
#[derive(Debug, Clone)]
pub struct DuReport {
    pub json: Value,
    pub notes: Vec<DuNote>,
}

/// 收集 `aigit disk du --json` 的完整报告。
pub fn collect(repo: &Repo) -> Result<DuReport> {
    let cfg = Config::load(repo)?;
    let discover = find::discover_all(repo, &cfg)?;
    let procs = crate::process::snapshot(repo).ok();
    let changes_by_dir = trunk::query_aigit_changes(repo)?;
    let main_commit = repo.main_commit()?;
    let (held_map, all_measured) = measure_all_caches(&discover)?;

    let mut tracker = SpaceTracker::new(true);
    for wt in &discover.worktrees {
        tracker.register_path(&wt.path);
    }
    if repo.data_dir.is_dir() {
        tracker.register_path(&repo.data_dir);
    }
    for m in &all_measured {
        tracker.register_path(&m.candidate.path);
    }
    tracker.register_path(&repo.common_dir);
    let fs_before = tracker.snapshots(&cfg);

    let evaluated = sweep::evaluate_plan(
        all_measured,
        &cfg,
        procs.as_ref(),
        &held_map,
        &mut tracker,
        false,
        now(),
    );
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

    let center_bytes = if repo.data_dir.is_dir() {
        measure::measure_path_excluding(&repo.data_dir, &[]).bytes
    } else {
        0
    };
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
    let procs_skipped = procs.as_ref().map(|p| p.skipped);
    let mut notes = build_notes(platform::is_wsl(), cfg.max_size.is_some(), procs_skipped);
    notes.extend(discover.worktrees.iter().filter_map(|wt| {
        wt.declaration_error.as_ref().map(|error| DuNote {
            text: format!("{}：{error}", wt.path.display()),
            verbose_only: false,
        })
    }));
    let note_texts: Vec<&str> = notes.iter().map(|n| n.text.as_str()).collect();

    let json = json!({
        "ok": true,
        "dirs": dir_rows,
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
        "skipped_procs": procs_skipped,
        "notes": note_texts,
    });
    Ok(DuReport { json, notes })
}

pub fn format_skipped_procs_note(n: usize) -> String {
    format!("进程表有 {n} 个进程的信息未能完整读取")
}

pub fn build_notes(is_wsl: bool, has_max_size: bool, procs_skipped: Option<usize>) -> Vec<DuNote> {
    let mut notes = Vec::new();
    if is_wsl && !has_max_size {
        notes.push(DuNote {
            text: "当前运行在 WSL 中且未设 aigit-disk.maxSize：虚拟盘看到的剩余空间可能大于宿主机实际剩余，建议设置 aigit-disk.maxSize".into(),
            verbose_only: false,
        });
    }
    match procs_skipped {
        Some(n) if n > 0 => {
            notes.push(DuNote {
                text: format_skipped_procs_note(n),
                verbose_only: true,
            });
        }
        Some(_) => {}
        None => {
            notes.push(DuNote {
                text: "当前无法读取进程表，统计时未将缓存计为可清理".into(),
                verbose_only: false,
            });
        }
    }
    notes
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

/// 渲染给人看的 `du` 文字版（默认不显示进程表部分缺项的提示）。
pub fn render(report: &DuReport) -> String {
    render_with_verbose(report, false)
}

/// 渲染给人看的 `du` 文字版；`verbose = true` 时显示进程表部分缺项的数量。
pub fn render_with_verbose(report: &DuReport, verbose: bool) -> String {
    let now_secs = now();
    let json = &report.json;
    let mut lines = Vec::new();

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
    for c in center_caches {
        lines.push(render_cache_line(c, now_secs));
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

    for note in &report.notes {
        if !verbose && note.verbose_only {
            continue;
        }
        lines.push(format!("提示：{}", note.text));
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
        lines.push(render_cache_line(c, now_secs));
    }
}

fn render_cache_line(c: &Value, now_secs: i64) -> String {
    let path = c["path"].as_str().unwrap_or("");
    let bytes = c["bytes"].as_u64().unwrap_or(0);
    let written = c["written"].as_i64().unwrap_or(0);
    let verdict = c["verdict"].as_str().unwrap_or("keep");
    let reason = c["reason"].as_str();
    let pids: Vec<u32> = c["pids"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok()))
        .collect();
    let action = if verdict == Verdict::Clean.verdict_str() {
        "可清".to_string()
    } else {
        format!("留（{}）", inuse::describe_reason(reason, &pids))
    };
    format!(
        "  缓存 {path}：{}，{}，{action}",
        format_bytes(bytes),
        format_age(now_secs, written),
    )
}

#[cfg(test)]
mod tests {
    use super::{DuReport, build_notes, render, render_with_verbose};
    use serde_json::json;

    #[test]
    fn notes_report_wsl_without_max_size_and_skipped_procs() {
        let n1 = build_notes(true, false, Some(12));
        assert_eq!(n1.len(), 2);
        assert!(
            !n1[0].verbose_only && n1[0].text.contains("WSL") && n1[0].text.contains("maxSize")
        );
        assert!(n1[1].verbose_only && n1[1].text.contains("12"));

        let n2 = build_notes(true, true, Some(0));
        assert!(n2.is_empty());

        let n3 = build_notes(false, false, None);
        assert_eq!(n3.len(), 1);
        assert!(!n3[0].verbose_only && n3[0].text.contains("进程表"));
    }

    #[test]
    fn render_hides_skipped_procs_by_default_and_shows_when_verbose() {
        let notes = build_notes(true, false, Some(41));
        let note_texts: Vec<&str> = notes.iter().map(|n| n.text.as_str()).collect();
        let report = DuReport {
            json: json!({
                "ok": true,
                "dirs": [],
                "center": {"dir": "/tmp/repo/.git/aigit", "bytes": 0, "caches": []},
                "filesystems": [],
                "totals": {"tracked": 0, "caches": 0, "generated": 0, "ignored": 0, "untracked": 0, "cleanable": 0},
                "skipped_procs": 41,
                "notes": note_texts,
            }),
            notes,
        };
        let normal = render(&report);
        assert!(normal.contains("WSL"), "非进程跳过提示应保留：\n{normal}");
        assert!(
            !normal.contains("信息未能完整读取"),
            "默认文本输出不应打印进程表部分缺项提示：\n{normal}"
        );
        let verbose = render_with_verbose(&report, true);
        assert!(
            verbose.contains("41 个进程的信息未能完整读取"),
            "--verbose 文本输出应照实打印：\n{verbose}"
        );
    }
}
