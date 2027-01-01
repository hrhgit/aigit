//! The comparison runs outside the automatic cleanup path. It never consumes
//! pending work or writes the cleanup state, holds, or budget.
use super::super::{Scan, Usage};
use super::{Roots, Rows, Walk, macos};
use crate::config::Config;
use crate::measure::MeasuredCache;
use crate::remove::{self, DiskWorkspace};
use crate::space::SpaceTracker;
use crate::{Repo, Result, budget, du, err, report::CacheReport, sweep};
use aigit_plugin_kit::{fsutil, git};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Instant;

const FORMAT: u32 = 1;
const FILE: &str = "compare.json";

#[derive(Default, Deserialize, Serialize)]
struct Book {
    version: u32,
    generation: u64,
    roots: Roots,
    rows: Rows,
}

fn load(path: &Path) -> Result<Book> {
    remove::check_optional_regular_file(path, FILE).map_err(remove::map_error)?;
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Book::default()),
        Err(e) => return Err(e.into()),
    };
    let book: Book = serde_json::from_slice(&data)?;
    if book.version != FORMAT {
        return err(
            "compare_format",
            format!("不支持第 {} 版计量记录，已保留原文件", book.version),
        );
    }
    Ok(book)
}

#[derive(Default, Serialize)]
struct Cost {
    wall_us: u64,
    cpu_us: u64,
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, Cost) {
    timed_by(macos::time_us, run)
}

fn timed_by<T>(clock: fn() -> u64, run: impl FnOnce() -> T) -> (T, Cost) {
    let start = Instant::now();
    let cpu = clock();
    let output = run();
    (
        output,
        Cost {
            wall_us: start.elapsed().as_micros() as u64,
            cpu_us: clock().saturating_sub(cpu),
        },
    )
}

struct Pass {
    usage: Usage,
    projected_bytes: u64,
    plan: Vec<(MeasuredCache, crate::inuse::Verdict)>,
    walk: Walk,
    roots: Roots,
    costs: Value,
}

fn observe(
    walk: &mut Walk,
    common: &Path,
    worktrees: &[git::WorktreeInfo],
    before: Book,
) -> Result<Roots> {
    let roots = worktrees
        .iter()
        .map(|wt| wt.path.as_path())
        .chain(std::iter::once(common))
        .map(fs::canonicalize)
        .collect::<std::io::Result<BTreeSet<_>>>()?;
    let (next, changes) = macos::observe(&roots, &before.roots);
    walk.changes = changes;
    for c in walk.changes.values_mut() {
        walk.aliases.append(&mut c.aliases);
    }
    walk.before = before.rows;
    Ok(next)
}

fn pass(repo: &Repo, cfg: &Config, when: i64, before: Option<Book>) -> Result<Pass> {
    git::clear_queries();
    let mut scan = Scan::for_du();
    let (worktrees, listing) = timed(|| repo.worktrees());
    let worktrees = worktrees?;
    let mut walk = Walk::default();
    // Take one root list per pass. Wait for both operations before restoring
    // any rows. Only compare uses an event stream, never du or cleanup.
    let ((samples, mut discovery), (history, journal)) =
        std::thread::scope(|scope| -> Result<_> {
            let worker = before
                .map(|book| {
                    std::thread::Builder::new().spawn_scoped(scope, || {
                        timed_by(macos::thread_us, || {
                            observe(&mut walk, &repo.common_dir, &worktrees, book)
                        })
                    })
                })
                .transpose()?;
            let caches = timed_by(macos::discovery_us, || {
                sweep::measure_for_du(repo, &worktrees, cfg, &mut scan)
            });
            let events = match worker {
                Some(handle) => handle
                    .join()
                    .map_err(|_| crate::Error::new("compare_failed", "读取系统变化记录意外中止"))?,
                None => (Ok(Roots::new()), Cost::default()),
            };
            Ok((caches, events))
        })?;
    discovery.wall_us += listing.wall_us;
    discovery.cpu_us += listing.cpu_us;
    let (discover, measured) = samples?;
    let roots = history?;
    let state = fs::canonicalize(&repo.state_dir)?;
    let (result, accounting) = timed(|| {
        scan.finish_with(
            repo,
            discover.worktrees.iter().map(|wt| &wt.path),
            measured.iter().map(|m| &m.candidate.path),
            |reader, dir| walk.layer(reader, dir, &state),
        )
    });
    let usage = result?;
    let (result, planning) = timed(|| -> Result<_> {
        let held = du::held_worktrees(&discover)?;
        let mut tracker = SpaceTracker::new(true);
        for wt in &discover.worktrees {
            tracker.register_path(&wt.path);
        }
        tracker.register_path(&repo.common_dir);
        tracker.register_path(&repo.data_dir);
        for m in &measured {
            tracker.register_cache(m);
        }
        tracker.build_goal = budget::goal(
            repo,
            cfg,
            budget::read(&repo.state_dir)?.as_ref(),
            Some(&usage),
            measured.iter(),
        );
        tracker.project = Some(usage.clone());
        let plan = sweep::evaluate_plan(measured, cfg, &held, &mut tracker, when);
        let after = tracker.project.expect("simulation retains the project");
        Ok((plan, after.bytes))
    });
    let (plan, projected_bytes) = result?;
    Ok(Pass {
        usage,
        walk,
        roots,
        plan,
        projected_bytes,
        costs: json!({"discovery": discovery, "journal": journal, "accounting":accounting, "planning":planning}),
    })
}

impl Pass {
    fn report(&self, elapsed: &Cost) -> Value {
        let events: usize = self.walk.changes.values().map(|c| c.events).sum();
        let gaps: Vec<_> = self
            .walk
            .changes
            .iter()
            .filter_map(|(root, c)| Some(json!({"root": root, "reason": c.gap?})))
            .collect();
        let plan: Vec<_> = self
            .plan
            .iter()
            .map(|(m, v)| {
                let mut item = json!(CacheReport::from_measured(m, v));
                item["exclusive"] = json!(self.usage.exclusive(&m.candidate.path));
                item
            })
            .collect();
        json!({
            "projected_bytes": self.projected_bytes, "bytes": self.usage.bytes, "center_bytes": self.usage.center_bytes,
            "read": self.walk.read, "reused": self.walk.reused, "shared": self.walk.shared,
            "files_read": self.walk.files_read, "files_saved": self.walk.files_saved,
            "alias_ids": self.walk.aliases.len(), "events": events, "rescan": gaps, "plan": plan,
            "cost": elapsed, "phases": self.costs,
        })
    }

    fn difference(&self, other: &Self) -> Option<Value> {
        let first = |kind: &str, path: &Path| json!({"kind":kind, "path":path});
        let brief = |row: &super::Row| {
            json!({
                "unique": row.unique, "entries": row.entries, "id": row.id,
                "modified": row.modified, "file_ids": row.file_ids, "subdirs": row.children.len(),
            })
        };
        let directory = |path: &Path| {
            json!({
                "kind": "directory", "path": path,
                "full": self.walk.after.get(path).map(brief),
                "incremental": other.walk.after.get(path).map(brief),
                "reported": !other.walk.reusable(path),
            })
        };
        let mut left = self.walk.after.iter();
        let mut right = other.walk.after.iter();
        loop {
            match (left.next(), right.next()) {
                (None, None) => break,
                (Some(a), Some(b)) if a == b => continue,
                (Some((a, _)), Some((b, _))) => return Some(directory(a.min(b))),
                (Some((path, _)), None) | (None, Some((path, _))) => {
                    return Some(directory(path));
                }
            }
        }
        for (a, b) in self.plan.iter().zip(&other.plan) {
            let path = &a.0.candidate.path;
            if a != b {
                return Some(first("plan", path));
            }
            if self.usage.caches.get(path) != other.usage.caches.get(path) {
                return Some(first("cache", path));
            }
        }
        if self.plan.len() != other.plan.len() {
            return Some(json!({"kind":"cache_count"}));
        }
        (self.usage != other.usage || self.projected_bytes != other.projected_bytes)
            .then(|| json!({"kind":"usage"}))
    }
}

pub struct Comparison(Value);
impl Comparison {
    pub fn json(&self) -> &Value {
        &self.0
    }
    pub fn matches(&self) -> bool {
        self.0["ok"] == true
    }
    pub fn render(&self) -> String {
        let row = &self.0["incremental"];
        let result = if self.matches() {
            format!("对账一致，项目占用 {} 字节", row["bytes"])
        } else {
            format!("对账不一致，保留旧记录。差异 {}", self.0["difference"])
        };
        format!(
            "{result}。增量计量重读 {} 个目录，沿用 {} 个。完整计量 {} 微秒，增量计量 {} 微秒。未清理缓存。",
            row["read"],
            row["reused"],
            self.0["full"]["cost"]["wall_us"],
            self.0["incremental_total"]["wall_us"]
        )
    }
}

/// Two separate discoveries and plans, sharing just the policy and the age
/// threshold. Alternate their order. Hold the comparison lock from load through
/// atomic replacement so an older writer cannot publish after a newer one.
pub fn compare_usage(repo: &Repo, rebuild: bool) -> Result<Comparison> {
    let disk = DiskWorkspace::open_or_create(&repo.state_dir).map_err(remove::map_error)?;
    // Keep the real sweep free to run. Taking its lock would make us
    // responsible for starting a pending cleanup after a diagnostic.
    let Some(_lock) = fsutil::try_lock_exclusive_checked(&disk.state_dir().join("compare.lock"))?
    else {
        return err("busy", "另一次对账正在使用计量目录");
    };
    let cfg = Config::load(repo)?;
    let path = disk.state_dir().join(FILE);
    let (book, load_cost) = timed(|| load(&path));
    let mut book = book?;
    if rebuild {
        book.roots.clear();
        book.rows.clear();
    }
    let generation = book
        .generation
        .checked_add(1)
        .ok_or_else(|| crate::Error::new("compare_format", "计量代数超出范围"))?;
    let full_first = generation % 2 == 1;
    let when = crate::now();
    let baseline = || timed(|| pass(repo, &cfg, when, None));
    let candidate = || timed(|| pass(repo, &cfg, when, Some(book)));
    let ((full, full_time), (inc, inc_time)) = if full_first {
        (baseline(), candidate())
    } else {
        let inc = candidate();
        (baseline(), inc)
    };
    let (full, inc) = (full?, inc?);
    let difference = full.difference(&inc);
    let mut value = json!({
        "ok":difference.is_none(), "difference":difference, "full_first":full_first,
        "full":full.report(&full_time), "incremental":inc.report(&inc_time), "load":load_cost,
        "generation":generation - 1, "save":null, "book_bytes":null,
    });
    let mut total = Cost {
        cpu_us: inc_time.cpu_us + load_cost.cpu_us,
        wall_us: inc_time.wall_us + load_cost.wall_us,
    };
    if difference.is_none() {
        let next = Book {
            version: FORMAT,
            generation,
            rows: inc.walk.after,
            roots: inc.roots,
        };
        let (saved, cost) = timed(|| -> Result<usize> {
            let bytes = serde_json::to_vec(&next)?;
            // A reconstructible diagnostic sample. Publish rows and cursors
            // in one rename, with no durability promise across power loss.
            fsutil::write_private_atomic(&path, &bytes, false, false)?;
            Ok(bytes.len())
        });
        value["book_bytes"] = json!(saved?);
        value["generation"] = json!(generation);
        total.cpu_us += cost.cpu_us;
        total.wall_us += cost.wall_us;
        value["save"] = json!(cost);
    }
    value["incremental_total"] = json!(total);
    Ok(Comparison(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::incremental::Row;

    #[test]
    fn equal_totals_do_not_hide_opposite_errors() {
        let sample = |a, b| {
            let row = |unique| Row {
                id: (1, 1),
                modified: std::time::UNIX_EPOCH,
                unique,
                entries: 1,
                file_ids: Some((1, 1)),
                children: vec![],
            };
            let mut walk = Walk::default();
            walk.after.insert("/a".into(), row(a));
            walk.after.insert("/b".into(), row(b));
            let usage = Usage {
                bytes: a + b,
                ..Usage::default()
            };
            Pass {
                usage,
                walk,
                projected_bytes: a + b,
                plan: vec![],
                roots: Roots::new(),
                costs: Value::Null,
            }
        };
        let left = sample(4096, 8192);
        let right = sample(8192, 4096);
        assert_eq!(left.usage, right.usage);
        let difference = left.difference(&right).unwrap();
        assert_eq!(difference["kind"], "directory");
        assert_eq!(difference["path"], "/a");
        assert_eq!(difference["full"]["unique"], 4096);
        assert_eq!(difference["incremental"]["unique"], 8192);
    }
}
