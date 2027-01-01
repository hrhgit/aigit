//! Repository-wide queue execution (`aigit queue run`), check dispatch,
//! background wakeup, `queue retry`, and `queue_alarms`.
//!
//! `runner.lock` serializes selection. Independent entries and worktrees
//! can be serviced by other invocations during a slow callback.
mod checks;
mod kick;
mod ops;
mod record_db;
pub(crate) mod record_gap;
mod wake;

pub(crate) use checks::{RUNNER_LOCK, has_work};
pub(crate) use kick::{kick, kick_with, probe_work};
pub(crate) use ops::{alarms, broken_checks, retry_entry};
pub(crate) use wake::{FollowWait, retire as release_follow};

use crate::background;
use crate::center::Center;
use crate::follow::FollowRun;
use crate::mirror::AlignResult;
use aigit_core::error::Result;
use serde_json::{Value, json};

fn finish_run_reply(running: bool, processed: u64, all: Vec<String>) -> (Value, String) {
    let more = match all.len() {
        0 => String::new(),
        n => format!("，把主干并进了 {n} 个工作目录"),
    };
    let r = json!({"running": running, "processed": processed, "brought": all});
    let text = if running && processed == 0 && more.is_empty() {
        "已经有一个处理程序在跑".to_string()
    } else {
        format!("处理了 {processed} 个请求{more}")
    };
    (r, text)
}

/// Which phases the next round tries.
struct Want {
    checks: bool,
    walk: bool,
}

/// `aigit queue run`: ask `pre-land` checks and write their verdicts, then
/// align `aigit.main`, spread main to idle work directories, and run auto git
/// maintenance after a batch of checks.
///
/// Each phase is retried in-process after its lock is released whenever the
/// real state (queue work, `spread`, alignment of the branch `main`, freed
/// transient locks) says so, so a concurrent landing, enqueue, `connect`, or
/// workdir unlock never loses its wakeup. `running` in the reply says another
/// process held a lock this run wanted.
pub(crate) fn run(center: &Center, initial: AlignResult) -> Result<(Value, String)> {
    #[cfg(test)]
    let result = run_with_hooks(center, initial, &mut || {}, &mut || {});
    #[cfg(not(test))]
    let result = run_inner(center, initial);
    wake::retire(center);
    result
}

#[cfg(test)]
pub(crate) fn run_with_hooks(
    center: &Center,
    initial: AlignResult,
    on_empty_locked: &mut dyn FnMut(),
    before_recheck: &mut dyn FnMut(),
) -> Result<(Value, String)> {
    run_inner(center, initial, on_empty_locked, before_recheck)
}

fn run_inner(
    center: &Center,
    initial: AlignResult,
    #[cfg(test)] on_empty_locked: &mut dyn FnMut(),
    #[cfg(test)] before_recheck: &mut dyn FnMut(),
) -> Result<(Value, String)> {
    let mut walker = FollowRun::new(initial);
    let mut reasked = checks::Reasked::new();
    let (mut processed, mut running) = (0u64, false);
    let mut want = Want {
        checks: true,
        walk: true,
    };
    loop {
        let batch = if want.checks {
            #[cfg(test)]
            let b = checks::dispatch_with_hook(center, &mut reasked, on_empty_locked)?;
            #[cfg(not(test))]
            let b = checks::dispatch(center, &mut reasked)?;
            b
        } else {
            checks::Batch::default()
        };
        running |= batch.busy;
        center.done();
        let pass = if want.walk {
            Some(walker.step(center)?)
        } else {
            None
        };
        let asked_now = batch.asked;
        processed += asked_now;
        if asked_now > 0 {
            run_maintenance(center);
        }
        if batch.busy && asked_now == 0 && pass.is_none() {
            break;
        }
        center.done();
        #[cfg(test)]
        before_recheck();
        want = Want {
            checks: checks::has_work_with(center, &reasked)?,
            walk: walker.recheck(center, pass.as_ref(), asked_now > 0)?,
        };
        if !want.checks && !want.walk {
            break;
        }
    }
    record_gap::run(center)?;
    Ok(finish_run_reply(running, processed, walker.into_brought()))
}

/// Run `git maintenance run --auto` once after a batch of work has finished.
fn run_maintenance(center: &Center) {
    center.done();
    let mut lines = Vec::new();
    match center
        .git
        .exec(&["maintenance", "run", "--auto"], &[], None)
    {
        Ok(out) => {
            if out.code != 0 {
                lines.push(format!(
                    "aigit: git maintenance run --auto 退出码 {}",
                    out.code
                ));
            }
            for text in [out.stdout.trim(), out.stderr.trim()] {
                if !text.is_empty() {
                    lines.push(text.to_string());
                }
            }
        }
        Err(e) => {
            lines.push(format!(
                "aigit: 没能运行 git maintenance run --auto：{}",
                e.message
            ));
        }
    }
    if lines.is_empty() {
        return;
    }
    let log = center.dir.join("queue.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    {
        use std::io::Write;
        for line in lines {
            let row = background::row("warn", "git", "maintenance", &line);
            let _ = writeln!(f, "{row}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{checks, finish_run_reply, run_with_hooks};
    use crate::center::Center;
    use crate::mirror::AlignResult;
    use crate::workdir::{Describe, WorkDir, publish_only};
    use aigit_core::platform::{LockGuard, write_shell_script};
    use serde_json::json;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestRepo {
        root: PathBuf,
        repo: PathBuf,
        center: Center,
    }

    impl TestRepo {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "aigit-det-wakeup-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            let repo = root.join("repo");
            fs::create_dir_all(&repo).unwrap();
            Self {
                root: root.clone(),
                repo: repo.clone(),
                center: {
                    Self::git_at(&root, &repo, &["init", "-q", "-b", "main"]);
                    Self::git_at(&root, &repo, &["config", "user.name", "tester"]);
                    Self::git_at(&root, &repo, &["config", "user.email", "t@example.invalid"]);
                    fs::write(repo.join("base.txt"), "base\n").unwrap();
                    Self::git_at(&root, &repo, &["add", "base.txt"]);
                    Self::git_at(&root, &repo, &["commit", "-q", "-m", "init"]);
                    let common = Center::common_dir(&repo).unwrap();
                    Center::init(&common, &repo, Some("main")).unwrap()
                },
            }
        }

        fn git_at(root: &Path, dir: &Path, args: &[&str]) -> String {
            let out = Command::new("git")
                .current_dir(dir)
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", root.join(".config"))
                .env("GIT_CONFIG_GLOBAL", root.join("gitconfig"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        }

        fn git(&self, dir: &Path, args: &[&str]) -> String {
            Self::git_at(&self.root, dir, args)
        }

        fn connect(&self, name: &str) -> PathBuf {
            let dir = self.root.join(name);
            let main = self.center.main_info(true).unwrap().main;
            self.git(
                &self.repo,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    &format!("aigit/{name}"),
                    dir.to_str().unwrap(),
                    &main,
                ],
            );
            let wd = WorkDir::open(&self.center, &dir).unwrap();
            wd.enlist().unwrap();
            wd.save().unwrap();
            dir
        }

        fn publish_change(&self, dir: &Path, file: &str, content: &str) -> (String, String) {
            fs::write(dir.join(file), content).unwrap();
            let mut wd = WorkDir::open(&self.center, dir).unwrap();
            let res = publish_only(
                &self.center,
                &mut wd,
                &Describe::default(),
                &[],
                &[],
                false,
                dir,
            )
            .unwrap();
            let change = wd.state.change.clone().expect("publish sets change id");
            let version = res["published"]
                .as_str()
                .expect("publish returns version")
                .to_string();
            (change, version)
        }

        fn install_pass_hook(&self) {
            let hooks = self.center.dir.join("hooks");
            fs::create_dir_all(&hooks).unwrap();
            write_shell_script(&hooks.join("pre-land"), "exit 0\n").unwrap();
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn finish_run_reply_formats_busy_idle_and_progress_cases() {
        let (val, text) = finish_run_reply(true, 0, vec![]);
        assert_eq!(val, json!({"running": true, "processed": 0, "brought": []}));
        assert_eq!(text, "已经有一个处理程序在跑");

        let (val, text) = finish_run_reply(false, 2, vec!["/w1".into(), "/w2".into()]);
        assert_eq!(
            val,
            json!({"running": false, "processed": 2, "brought": ["/w1", "/w2"]})
        );
        assert_eq!(text, "处理了 2 个请求，把主干并进了 2 个工作目录");

        let (val, text) = finish_run_reply(true, 0, vec!["/w1".into()]);
        assert_eq!(
            val,
            json!({"running": true, "processed": 0, "brought": ["/w1"]})
        );
        assert_eq!(text, "处理了 0 个请求，把主干并进了 1 个工作目录");
    }

    // 确定性覆盖“入队撞上 runner 持锁查空、即将放锁”的窗口（替代盲撞竞态）：
    // 1. 钩子只在 runner 持着 `runner.lock`、查完队列为空、即将 `drop(lock)` 时触发；
    // 2. 当场断言外部 `try_runner_lock` 返回 `None`（即并发 `land` 的 `kick` 必定放弃）；
    // 3. 当场入队一条需要 `pre-land` 检查的新改动，放行 runner；
    // 4. 断言 runner 退出前必定复查到它、问完检查并把它落地。
    #[test]
    fn enqueue_while_runner_holds_lock_is_picked_up_without_lost_wakeup() {
        let t = TestRepo::new("enqueue-window");
        t.install_pass_hook();
        let w1 = t.connect("w1");
        let (change, version) = t.publish_change(&w1, "a.txt", "hello\n");

        let mut fired = 0usize;
        let mut entry_id = 0i64;
        let (reply, _) = run_with_hooks(
            &t.center,
            AlignResult::default(),
            &mut || {
                if fired > 0 {
                    return;
                }
                fired += 1;
                // Simulate a concurrent `land --no-wait` calling `kick`: it cannot take `runner.lock`.
                assert!(
                    checks::try_runner_lock(&t.center.dir).unwrap().is_none(),
                    "runner.lock must still be held when the enqueue window fires"
                );
                let res = t
                    .center
                    .ask(json!({"op": "enqueue", "change": change, "version": version}))
                    .unwrap();
                entry_id = res["entry"].as_i64().unwrap();
            },
            &mut || {},
        )
        .unwrap();

        assert_eq!(fired, 1, "enqueue window hook must fire exactly once");
        assert_eq!(reply["processed"], 1, "{reply}");
        let q = t.center.ask(json!({"op": "queue", "all": true})).unwrap();
        let entry = q["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["entry"] == entry_id)
            .unwrap();
        assert_eq!(entry["state"], "landed", "{entry}");
        assert_eq!(t.git(&t.repo, &["show", "refs/aigit/main:a.txt"]), "hello");
        assert_eq!(
            t.git(&w1, &["rev-parse", "HEAD"]),
            t.center.main_info(true).unwrap().main
        );
    }

    // 确定性覆盖“runner 扫完工作目录、即将 recheck 前，被锁目录刚好放锁”的窗口：
    // 1. 先让主干前进到 `m1`，但用 `aigit-work.lock` 锁住 `w1`；
    // 2. `walker.step` 跳过被锁的 `w1`；
    // 3. 在 `before_recheck` 钩子里断言 `w1` 仍落后，然后放开 `aigit-work.lock`；
    // 4. 断言 runner 退出前自己通过 `recheck` 发现并补跟了 `w1`。
    #[test]
    fn workdir_unlocked_before_recheck_is_followed_without_lost_wakeup() {
        let t = TestRepo::new("unlock-window");
        let w1 = t.connect("w1");
        let w2 = t.connect("w2");

        // Lock w1 before main advances so the first walk pass cannot update it.
        let w1_gitdir =
            PathBuf::from(t.git(&w1, &["rev-parse", "--path-format=absolute", "--git-dir"]));
        let mut held = Some(
            LockGuard::try_take(&w1_gitdir.join("aigit-work.lock"))
                .unwrap()
                .unwrap(),
        );

        let (change, version) = t.publish_change(&w2, "b.txt", "world\n");
        let enq = t
            .center
            .ask(json!({"op": "enqueue", "change": change, "version": version}))
            .unwrap();
        assert!(enq["entry"].as_i64().is_some(), "{enq}");

        let mut fired = 0usize;
        run_with_hooks(&t.center, AlignResult::default(), &mut || {}, &mut || {
            if fired > 0 {
                return;
            }
            fired += 1;
            let main = t.center.main_info(true).unwrap().main;
            assert_ne!(
                t.git(&w1, &["rev-parse", "HEAD"]),
                main,
                "w1 must still be behind while its work lock is held"
            );
            // Simulate the competing command dropping `aigit-work.lock` right before recheck.
            drop(held.take());
        })
        .unwrap();

        assert_eq!(fired, 1, "unlock window hook must fire exactly once");
        let main = t.center.main_info(true).unwrap().main;
        assert_eq!(t.git(&w1, &["rev-parse", "HEAD"]), main);
        assert_eq!(fs::read_to_string(w1.join("b.txt")).unwrap(), "world\n");
    }
}
