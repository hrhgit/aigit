//! Scenario execution state, recovery passes, and top-level runner.
use crate::common::{Lab, MAIN};
use crate::faults::{inject_fault, install_hook, unblock_hook};
use crate::invariants::{
    ObservedEvent, RecordedVersion, capture_recovery_snapshot, check_event_seqs_monotonic_unique,
    check_landings_match_main, check_main_descendant_monotonic,
    check_queue_drains_when_hook_resolves, check_recorded_versions_not_lost,
    check_recovery_idempotent,
};
use crate::rng::Scenario;
use crate::storage;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub struct WdSlot {
    pub name: String,
    pub path: PathBuf,
    pub alive: bool,
    pub edit_seq: usize,
}

pub struct SimState {
    pub seed: u64,
    pub lab: Lab,
    pub follow: bool,
    pub workdirs: Vec<WdSlot>,
    pub main_history: Vec<String>,
    pub recorded_versions: Vec<RecordedVersion>,
    pub recorded_set: BTreeSet<String>,
    pub power_lost_commits: BTreeSet<String>,
    pub power_expected_files: Vec<(usize, String, String)>,
    pub power_expected_changes: Vec<(usize, String)>,
    pub observed_events: Vec<ObservedEvent>,
    pub event_cursor: i64,
    pub req_seq: usize,
    pub trace: Vec<String>,
}

impl SimState {
    fn new(scenario: &Scenario) -> Self {
        let lab = Lab::new(&format!("sim-{}", scenario.seed));
        if !scenario.follow {
            lab.no_follow();
        }
        install_hook(&lab, &scenario.hook);
        let mut workdirs = Vec::with_capacity(scenario.workdirs);
        for i in 0..scenario.workdirs {
            let name = format!("w{i}");
            let path = lab.root.join(&name);
            let r = lab.run(
                &lab.repo(),
                &["connect", path.to_str().unwrap()],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            assert_eq!(r.code, 0, "connect {name} failed: {} {}", r.out, r.err);
            workdirs.push(WdSlot {
                name,
                path,
                alive: true,
                edit_seq: 0,
            });
        }
        let initial_main = lab.main();
        Self {
            seed: scenario.seed,
            lab,
            follow: scenario.follow,
            workdirs,
            main_history: vec![initial_main],
            recorded_versions: vec![],
            recorded_set: BTreeSet::new(),
            power_lost_commits: BTreeSet::new(),
            power_expected_files: vec![],
            power_expected_changes: vec![],
            observed_events: vec![],
            event_cursor: 0,
            req_seq: 0,
            trace: vec![],
        }
    }

    pub fn log(&mut self, msg: String) {
        self.trace.push(msg);
    }

    pub fn wd_path(&self, idx: usize) -> PathBuf {
        self.workdirs[idx].path.clone()
    }

    pub fn record_main(&mut self) {
        let cur = self.lab.main();
        if self.main_history.last() != Some(&cur) {
            self.main_history.push(cur);
        }
    }

    /// Ensure at least one workdir is alive (reconnecting a fresh one if all were removed).
    pub fn ensure_live_wd(&mut self, preferred: usize) -> usize {
        if preferred < self.workdirs.len() && self.workdirs[preferred].alive {
            return preferred;
        }
        if let Some(idx) = self.workdirs.iter().position(|w| w.alive) {
            return idx;
        }
        let idx = self.workdirs.len();
        let name = format!("w{idx}");
        let path = self.lab.root.join(&name);
        self.lab
            .quiet(&self.lab.repo(), &["connect", path.to_str().unwrap()]);
        self.workdirs.push(WdSlot {
            name,
            path,
            alive: true,
            edit_seq: 0,
        });
        idx
    }

    /// Connect (or reuse) a clean helper workdir that only touches `prep.txt`.
    pub fn prep_wd(&mut self) -> PathBuf {
        let path = self.lab.root.join("w_prep");
        if !path.exists() {
            let r = self.lab.run(
                &self.lab.repo(),
                &["connect", path.to_str().unwrap()],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            assert_eq!(r.code, 0, "connect w_prep failed: {} {}", r.out, r.err);
        }
        path
    }

    pub fn edit_private(&mut self, wd: usize, tag: &str) -> String {
        self.workdirs[wd].edit_seq += 1;
        let seq = self.workdirs[wd].edit_seq;
        let file = format!("w{wd}.txt");
        let path = self.wd_path(wd);
        self.lab
            .write(&path, &file, &format!("{tag}-w{wd}-{seq}\n"));
        file
    }

    /// Record any newly-committed versions from the center into `recorded_versions`.
    pub fn sync_recorded_from_db(&mut self) {
        for row in storage::versions(&self.lab) {
            let (commit, change, tree) = (row.commit, row.change, row.tree);
            if self.recorded_set.insert(commit.clone()) {
                self.recorded_versions.push(RecordedVersion {
                    change,
                    commit,
                    tree,
                });
            }
        }
    }

    pub fn publish_wd(&mut self, wd: usize, by_path: bool) -> Result<(String, String), String> {
        let path = self.wd_path(wd);
        let file = format!("w{wd}.txt");
        let args: Vec<&str> = if by_path && path.join(&file).exists() {
            vec!["publish", "--path", &file]
        } else {
            vec!["publish"]
        };
        let r = self
            .lab
            .run(&path, &args, &[("AIGIT_NO_RUNNER", "1")], None);
        self.record_main();
        if r.code != 0 {
            return Err(format!("publish on w{wd} failed: {} {}", r.out, r.err));
        }
        self.sync_recorded_from_db();
        let change = r.json["status"]["change"]["id"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let ver = r.json["published"]
            .as_str()
            .or_else(|| r.json["status"]["version"]["commit"].as_str())
            .unwrap_or("")
            .to_string();
        Ok((change, ver))
    }

    /// Enqueue a guaranteed conflict-free edit on `w_prep` (`prep.txt`).
    pub fn enqueue_clean_prep(&mut self, tag: &str) -> Result<i64, String> {
        let path = self.prep_wd();
        self.req_seq += 1;
        let seq = self.req_seq;
        self.lab.write(&path, "prep.txt", &format!("{tag}-{seq}\n"));
        let r = self.lab.run(
            &path,
            &["land", "--no-wait"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        self.sync_recorded_from_db();
        self.record_main();
        if r.code != 0 {
            return Err(format!("enqueue_clean_prep failed: {} {}", r.out, r.err));
        }
        r.json["entry"]["entry"]
            .as_i64()
            .ok_or_else(|| format!("missing entry id in land output: {}", r.out))
    }

    /// Enqueue and immediately land a clean `prep.txt` edit (forcing hook allow).
    pub fn land_clean_prep_now(&mut self, tag: &str) -> Result<(), String> {
        let entry_id = self.enqueue_clean_prep(tag)?;
        let flag = self.lab.data().join("sim-hook-force-allow");
        std::fs::write(&flag, "").unwrap();
        let r = self.lab.run(
            &self.lab.repo(),
            &["queue", "run"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        let _ = std::fs::remove_file(&flag);
        self.record_main();
        if r.code != 0 {
            return Err(format!(
                "land_clean_prep_now queue run failed: {} {}",
                r.out, r.err
            ));
        }
        let state = self.lab.quiet(&self.lab.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["entry"] == entry_id))
            .and_then(|e| e["state"].as_str())
            .unwrap_or("")
            .to_string();
        if state != "landed" {
            return Err(format!(
                "expected prep entry {entry_id} to land, got {state:?}"
            ));
        }
        Ok(())
    }

    /// Pick a live workdir that cleanly syncs to current main with a clean tree
    /// (so piggybacked landings during `land_clean_prep_now` cannot conflict with
    /// uncommitted/local shared-file edits), or connect a new one.
    pub fn pick_clean_sync_wd(&mut self) -> usize {
        for i in 0..self.workdirs.len() {
            if !self.workdirs[i].alive {
                continue;
            }
            let p = self.wd_path(i);
            let sr = self
                .lab
                .run(&p, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
            self.sync_recorded_from_db();
            self.record_main();
            if sr.code == 0
                && sr.json["pending"].as_array().is_none_or(Vec::is_empty)
                && self.lab.status(&p).is_empty()
                && self.lab.git(&p, &["rev-parse", "HEAD"]) == self.lab.main()
            {
                return i;
            }
        }
        let idx = self.workdirs.len();
        let name = format!("w{idx}");
        let path = self.lab.root.join(&name);
        self.lab
            .quiet(&self.lab.repo(), &["connect", path.to_str().unwrap()]);
        self.workdirs.push(WdSlot {
            name,
            path,
            alive: true,
            edit_seq: 0,
        });
        idx
    }

    pub fn poll_events(&mut self) {
        let since = self.event_cursor.to_string();
        let r = self.lab.quiet(
            &self.lab.repo(),
            &["events", "--since", &since, "--limit", "100000"],
        );
        for e in r["events"].as_array().into_iter().flatten() {
            if let Some(seq) = e["seq"].as_i64() {
                self.observed_events.push(ObservedEvent {
                    seq,
                    kind: e["kind"].as_str().unwrap_or("").to_string(),
                    change: e["change"].as_str().map(str::to_string),
                    data: e["data"].clone(),
                });
                self.event_cursor = self.event_cursor.max(seq);
            }
        }
    }

    fn drain_recovery_queue(&mut self, pass: usize) -> Result<(), String> {
        for round in 0..12 {
            let waiting: Vec<i64> = self.lab.quiet(&self.lab.repo(), &["queue", "ls"])["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["state"] == "waiting")
                .filter_map(|e| e["entry"].as_i64())
                .collect();
            for id in &waiting {
                let rr = self.lab.run(
                    &self.lab.repo(),
                    &["queue", "retry", &id.to_string()],
                    &[("AIGIT_NO_RUNNER", "1")],
                    None,
                );
                if rr.code != 0 {
                    return Err(format!(
                        "recovery pass {pass} retry {id} failed: {} {}",
                        rr.out, rr.err
                    ));
                }
            }
            let qr = self.lab.run(
                &self.lab.repo(),
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            if qr.code != 0 {
                return Err(format!(
                    "recovery pass {pass} `queue run` failed: {} {}",
                    qr.out, qr.err
                ));
            }
            self.record_main();
            if pass == 2 && qr.json["processed"].as_i64().unwrap_or(0) != 0 {
                return Err(format!(
                    "second recovery pass processed {} entries (expected 0)",
                    qr.json["processed"]
                ));
            }
            let active = self.lab.quiet(&self.lab.repo(), &["queue", "ls"])["entries"]
                .as_array()
                .map_or(0, Vec::len);
            if active == 0 {
                return Ok(());
            }
            if round == 11 {
                return Err(format!(
                    "recovery pass {pass} did not drain queue after 12 rounds"
                ));
            }
        }
        Ok(())
    }

    fn run_recovery_pass(&mut self, pass: usize) -> Result<(), String> {
        // Half the scenarios kick recovery via normal `status` (which spawns
        // the background runner); the rest drive recovery explicitly.
        if pass == 1 && (self.seed / 4).is_multiple_of(2) {
            let st = self.lab.run(&self.lab.repo(), &["status"], &[], None);
            if st.code != 0 {
                return Err(format!(
                    "recovery pass 1 `status` failed: {} {}",
                    st.out, st.err
                ));
            }
            self.lab.settle();
            self.record_main();
        }
        let r = self.lab.run(
            &self.lab.repo(),
            &["ls", "--all"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        if r.code != 0 {
            return Err(format!(
                "recovery pass {pass} `ls --all` failed: {} {}",
                r.out, r.err
            ));
        }
        self.record_main();
        self.drain_recovery_queue(pass)?;
        self.lab.settle();
        self.record_main();

        let live_paths: Vec<(usize, PathBuf)> = self
            .workdirs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.alive)
            .map(|(i, w)| (i, w.path.clone()))
            .collect();
        for (i, path) in live_paths {
            let mut sr = self
                .lab
                .run(&path, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
            if pass == 1 && sr.json["data"]["next"] == "recover" {
                self.recover_unsettled(i, &path)?;
                sr = self
                    .lab
                    .run(&path, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
            }
            let sync_conflict = sr.code == 1
                && sr.json["ok"] == true
                && sr.json["pending"].as_array().is_some_and(|p| !p.is_empty());
            if sr.code != 0 && !sync_conflict {
                return Err(format!(
                    "recovery pass {pass} sync w{i} failed: {} {}",
                    sr.out, sr.err
                ));
            }
            self.record_main();
        }
        if pass == 1 {
            self.sync_recorded_from_db();
        }
        self.log(format!("recovery pass {pass} completed"));
        Ok(())
    }

    /// 写到一半被杀、又只提交了其中几个文件，程序按设计停下等人确认。照它的提示预演再确认。
    fn recover_unsettled(&mut self, i: usize, path: &Path) -> Result<(), String> {
        let env = [("AIGIT_NO_RUNNER", "1")];
        let seen = self.lab.run(path, &["sync", "--recover"], &env, None);
        let code = seen.json["recover"]["code"].as_str().unwrap_or_default();
        let done = self.lab.run(path, &["sync", "--recover", code], &env, None);
        if seen.code != 0 || code.is_empty() || done.code != 0 {
            return Err(format!(
                "recover w{i} failed: {} {} {} {}",
                seen.out, seen.err, done.out, done.err
            ));
        }
        self.log(format!("recover w{i} -> {code}"));
        Ok(())
    }

    fn power_marker_removed_by_revert(&self, file: &str, marker: &str) -> bool {
        let repo = self.lab.repo();
        let last_touch = self.lab.git(
            &repo,
            &[
                "log",
                "-1",
                "--first-parent",
                "--format=%H",
                MAIN,
                "--",
                file,
            ],
        );
        if last_touch.is_empty() {
            return false;
        }
        let deleted = self.lab.git(
            &repo,
            &[
                "diff-tree",
                "--name-only",
                "-r",
                "--diff-filter=D",
                &format!("{last_touch}^1"),
                &last_touch,
                "--",
                file,
            ],
        );
        deleted == file
            && storage::landings(&self.lab).iter().any(|landing| {
                if landing.reverted_by.as_deref() != Some(last_touch.as_str()) {
                    return false;
                }
                let (code, content) = self
                    .lab
                    .git_code(&repo, &["show", &format!("{}:{file}", landing.main_commit)]);
                code == 0 && content.contains(marker)
            })
    }

    fn verify_power_cut_expectations(&self) -> Result<(), String> {
        for (wd, file, expected_marker) in &self.power_expected_files {
            if !self.workdirs[*wd].alive {
                continue;
            }
            let content = self.lab.read(&self.workdirs[*wd].path, file);
            if !content.contains(expected_marker) {
                // A recovered file can be landed successfully and then removed by a revert.
                if self.power_marker_removed_by_revert(file, expected_marker) {
                    continue;
                }
                return Err(format!(
                    "after power-cut recovery, w{wd}:{file} lost marker {expected_marker:?}: content={content:?}"
                ));
            }
            let ch =
                self.lab.quiet(&self.workdirs[*wd].path, &["status"])["status"]["change"]["id"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
            if !ch.is_empty() {
                let shown = self.lab.quiet(&self.lab.repo(), &["show", &ch]);
                let newest = shown["all_versions"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|v| v["commit"].as_str())
                    .unwrap_or("");
                if newest.is_empty() {
                    return Err(format!("change {ch} has no versions after power recovery"));
                }
                let tree_text = self
                    .lab
                    .git(&self.lab.repo(), &["show", &format!("{newest}:{file}")]);
                if !tree_text.contains(expected_marker) {
                    return Err(format!(
                        "center re-recorded version {newest} of {ch} missing {expected_marker:?}: {tree_text:?}"
                    ));
                }
            }
        }
        for (wd, expected_change) in &self.power_expected_changes {
            if !self.workdirs[*wd].alive {
                continue;
            }
            let shown = self.lab.run(
                &self.lab.repo(),
                &["show", expected_change],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            );
            if shown.code != 0 {
                return Err(format!(
                    "expected change {expected_change} (from w{wd}) missing in center after power recovery: {}",
                    shown.out
                ));
            }
        }
        Ok(())
    }
}

/// Execute a full scenario for `seed`, returning `Err(report)` on any failure.
pub fn run_scenario(seed: u64) -> Result<(), String> {
    let scenario = Scenario::generate(seed);
    let mut sim = SimState::new(&scenario);

    let result = (|| -> Result<(), String> {
        for (idx, op) in scenario.ops.iter().enumerate() {
            if idx == scenario.fault_at {
                inject_fault(&mut sim, scenario.fault)?;
            }
            sim.run_op(idx, op);
        }

        unblock_hook(&sim.lab);
        sim.run_recovery_pass(1)?;
        let active_wds: Vec<(String, PathBuf)> = sim
            .workdirs
            .iter()
            .filter(|w| w.alive)
            .map(|w| (w.name.clone(), w.path.clone()))
            .collect();
        let snap1 = capture_recovery_snapshot(&sim.lab, &active_wds, sim.follow);

        sim.run_recovery_pass(2)?;
        let snap2 = capture_recovery_snapshot(&sim.lab, &active_wds, sim.follow);

        check_main_descendant_monotonic(&sim.lab, &sim.main_history)?;
        check_landings_match_main(&sim.lab)?;
        check_recorded_versions_not_lost(
            &sim.lab,
            &sim.recorded_versions,
            &sim.power_lost_commits,
        )?;
        check_event_seqs_monotonic_unique(&sim.lab, &sim.observed_events)?;
        check_recovery_idempotent(&snap1, &snap2)?;
        check_queue_drains_when_hook_resolves(&sim.lab)?;
        sim.verify_power_cut_expectations()?;
        Ok(())
    })();

    if let Err(err) = result {
        let trace = sim.trace.join("\n  ");
        return Err(format!(
            "\n=== RANDOMIZED SCENARIO FAILED ===\n{}\nExecution trace:\n  {}\n\nFailure:\n  {}\n",
            scenario.describe(),
            trace,
            err
        ));
    }
    Ok(())
}
