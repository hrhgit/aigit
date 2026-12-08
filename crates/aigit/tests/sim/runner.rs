//! Scenario execution engine, recovery passes, and invariant verification.
use crate::common::Lab;
use crate::faults::{inject_fault, install_hook, unblock_hook};
use crate::invariants::{
    ObservedEvent, RecordedVersion, capture_recovery_snapshot, check_event_seqs_monotonic_unique,
    check_landings_match_main, check_main_first_parent_monotonic,
    check_queue_drains_when_hook_resolves, check_recorded_versions_not_lost,
    check_recovery_idempotent,
};
use crate::rng::{CloseKind, EditTarget, Scenario, StepOp};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;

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
        self.lab.quiet(&self.lab.repo(), &["connect", path.to_str().unwrap()]);
        self.workdirs.push(WdSlot {
            name,
            path,
            alive: true,
            edit_seq: 0,
        });
        idx
    }

    pub fn ensure_two_live_wds(&mut self) -> (usize, usize) {
        let first = self.ensure_live_wd(0);
        if let Some(second) = self
            .workdirs
            .iter()
            .enumerate()
            .position(|(i, w)| i != first && w.alive)
        {
            return (first, second);
        }
        let idx = self.workdirs.len();
        let name = format!("w{idx}");
        let path = self.lab.root.join(&name);
        self.lab.quiet(&self.lab.repo(), &["connect", path.to_str().unwrap()]);
        self.workdirs.push(WdSlot {
            name,
            path,
            alive: true,
            edit_seq: 0,
        });
        (first, idx)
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

    fn apply_edit(&mut self, wd: usize, target: EditTarget, tag: &str) -> String {
        self.workdirs[wd].edit_seq += 1;
        let seq = self.workdirs[wd].edit_seq;
        let path = self.wd_path(wd);
        match target {
            EditTarget::SharedLine(line) => {
                self.lab
                    .set_line(&path, "f.txt", line, &format!("{tag}-w{wd}-{seq}"));
                "f.txt".to_string()
            }
            EditTarget::SharedG => {
                self.lab
                    .write(&path, "g.txt", &format!("{tag}-w{wd}-{seq}\n"));
                "g.txt".to_string()
            }
            EditTarget::PrivateFile => {
                let file = format!("w{wd}.txt");
                self.lab
                    .write(&path, &file, &format!("{tag}-w{wd}-{seq}\n"));
                file
            }
        }
    }

    /// Record any newly-committed versions from SQLite into `recorded_versions`.
    pub fn sync_recorded_from_db(&mut self) {
        let db = Connection::open(self.lab.data().join("state.db")).unwrap();
        let mut stmt = db
            .prepare("SELECT commit_sha, change_id, tree FROM versions")
            .unwrap();
        let rows: Vec<(String, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        for (commit, change, tree) in rows {
            if self.recorded_set.insert(commit.clone()) {
                self.recorded_versions
                    .push(RecordedVersion { change, commit, tree });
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

    /// Enqueue a guaranteed clean private-file edit on `wd`.
    pub fn enqueue_clean_private(&mut self, wd: usize, tag: &str) -> Result<i64, String> {
        let path = self.wd_path(wd);
        // Reset workdir cleanly onto main if it has unresolved conflicts on shared files.
        let sync_r = self
            .lab
            .run(&path, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        if sync_r.code != 0
            || !sync_r.json["pending"]
                .as_array()
                .is_none_or(Vec::is_empty)
        {
            let _ = self
                .lab
                .run(&path, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
        }
        self.edit_private(wd, tag);
        let r = self.lab.run(
            &path,
            &["land", "--no-wait"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        self.sync_recorded_from_db();
        self.record_main();
        if r.code != 0 {
            return Err(format!(
                "enqueue_clean_private on w{wd} failed: {} {}",
                r.out, r.err
            ));
        }
        r.json["entry"]["entry"]
            .as_i64()
            .ok_or_else(|| format!("missing entry id in land output: {}", r.out))
    }

    /// Enqueue and immediately land a clean private-file edit (forcing hook allow).
    pub fn land_clean_now(&mut self, wd: usize, tag: &str) -> Result<(), String> {
        let entry_id = self.enqueue_clean_private(wd, tag)?;
        let flag = self.lab.data().join("sim-hook-force-allow");
        std::fs::write(&flag, "").unwrap();
        let r = self
            .lab
            .run(&self.lab.repo(), &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
        let _ = std::fs::remove_file(&flag);
        self.record_main();
        if r.code != 0 {
            return Err(format!("land_clean_now queue run failed: {} {}", r.out, r.err));
        }
        let state = self.lab.quiet(&self.lab.repo(), &["queue", "ls", "--all"])["entries"]
            .as_array()
            .and_then(|arr| arr.iter().find(|e| e["entry"] == entry_id))
            .and_then(|e| e["state"].as_str())
            .unwrap_or("")
            .to_string();
        if state != "landed" {
            return Err(format!("expected prep entry {entry_id} to land, got {state:?}"));
        }
        Ok(())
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

    fn run_op(&mut self, step: usize, op: &StepOp) {
        match op {
            StepOp::Publish {
                wd,
                target,
                commit_first,
                by_path,
            } => self.op_publish(step, *wd, *target, *commit_first, *by_path),
            StepOp::Land { wd, edit } => self.op_land(step, *wd, *edit),
            StepOp::RunQueue => {
                let r = self.lab.run(
                    &self.lab.repo(),
                    &["queue", "run"],
                    &[("AIGIT_NO_RUNNER", "1")],
                    None,
                );
                self.record_main();
                self.log(format!("step {step:02}: queue run -> code={}", r.code));
            }
            StepOp::Cancel { pick } => self.op_cancel(step, *pick),
            StepOp::Retry { pick } => self.op_retry(step, *pick),
            StepOp::Revert { pick, by_change } => self.op_revert(step, *pick, *by_change),
            StepOp::Close { wd, kind } => self.op_close(step, *wd, *kind),
            StepOp::Sync { wd } => self.op_sync(step, *wd),
            StepOp::PollEvents => {
                self.poll_events();
                self.log(format!(
                    "step {step:02}: poll_events -> cursor={}",
                    self.event_cursor
                ));
            }
            StepOp::RequestIdReplay { wd } => self.op_request_id_replay(step, *wd),
        }
    }

    fn op_publish(
        &mut self,
        step: usize,
        wd: usize,
        target: EditTarget,
        commit_first: bool,
        by_path: bool,
    ) {
        if !self.workdirs[wd].alive {
            self.log(format!("step {step:02}: publish w{wd} skipped (removed)"));
            return;
        }
        let file = self.apply_edit(wd, target, &format!("s{step}"));
        let path = self.wd_path(wd);
        if commit_first {
            self.lab.git(&path, &["add", &file]);
            let _ = self
                .lab
                .git_code(&path, &["commit", "-q", "-m", &format!("sim s{step}")]);
        }
        let args: Vec<&str> = if by_path {
            vec!["publish", "--path", &file]
        } else {
            vec!["publish"]
        };
        let r = self
            .lab
            .run(&path, &args, &[("AIGIT_NO_RUNNER", "1")], None);
        self.sync_recorded_from_db();
        self.record_main();
        self.log(format!(
            "step {step:02}: publish w{wd} ({file}, commit={commit_first}, by_path={by_path}) -> code={}",
            r.code
        ));
    }

    fn op_land(&mut self, step: usize, wd: usize, edit: Option<EditTarget>) {
        if !self.workdirs[wd].alive {
            self.log(format!("step {step:02}: land w{wd} skipped (removed)"));
            return;
        }
        if let Some(target) = edit {
            self.apply_edit(wd, target, &format!("l{step}"));
        }
        let path = self.wd_path(wd);
        let r = self.lab.run(
            &path,
            &["land", "--no-wait"],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        self.sync_recorded_from_db();
        self.record_main();
        self.log(format!(
            "step {step:02}: land --no-wait w{wd} -> code={} err={}",
            r.code,
            r.json["error"].as_str().unwrap_or("")
        ));
    }

    fn op_cancel(&mut self, step: usize, pick: usize) {
        let active = self.lab.quiet(&self.lab.repo(), &["queue", "ls"])["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if active.is_empty() {
            self.log(format!("step {step:02}: cancel skipped (no active entries)"));
            return;
        }
        let chosen = &active[pick % active.len()];
        let id = chosen["entry"].as_i64().unwrap();
        let r = self.lab.run(
            &self.lab.repo(),
            &["queue", "cancel", &id.to_string()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        self.log(format!(
            "step {step:02}: cancel entry {id} -> code={} state={}",
            r.code,
            r.json["state"].as_str().unwrap_or("")
        ));
    }

    fn op_retry(&mut self, step: usize, pick: usize) {
        let waiting: Vec<Value> = self.lab.quiet(&self.lab.repo(), &["queue", "ls"])["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|e| e["state"] == "waiting")
            .collect();
        if waiting.is_empty() {
            self.log(format!("step {step:02}: retry skipped (no waiting entries)"));
            return;
        }
        let chosen = &waiting[pick % waiting.len()];
        let id = chosen["entry"].as_i64().unwrap();
        let r = self.lab.run(
            &self.lab.repo(),
            &["queue", "retry", &id.to_string()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        self.log(format!("step {step:02}: retry entry {id} -> code={}", r.code));
    }

    fn op_revert(&mut self, step: usize, pick: usize, by_change: bool) {
        let db = Connection::open(self.lab.data().join("state.db")).unwrap();
        let live_landings: Vec<(String, String)> = db
            .prepare(
                "SELECT main_commit, change_id FROM landings
                 WHERE main_commit NOT IN (SELECT landing FROM reverted)
                 ORDER BY rowid",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        if live_landings.is_empty() {
            self.log(format!("step {step:02}: revert skipped (no live landings)"));
            return;
        }
        let (landing, change) = &live_landings[pick % live_landings.len()];
        let req = if by_change {
            json!({"op": "revert", "change": change})
        } else {
            json!({"op": "revert", "landing": landing})
        };
        let r = self.lab.request(req);
        self.record_main();
        self.log(format!(
            "step {step:02}: revert ({}) -> code={}",
            if by_change { change } else { landing },
            r.code
        ));
    }

    fn op_close(&mut self, step: usize, wd: usize, kind: CloseKind) {
        if !self.workdirs[wd].alive {
            self.log(format!("step {step:02}: close w{wd} skipped (removed)"));
            return;
        }
        let path = self.wd_path(wd);
        match kind {
            CloseKind::Close => {
                let r = self
                    .lab
                    .run(&path, &["close"], &[("AIGIT_NO_RUNNER", "1")], None);
                self.power_expected_changes.retain(|(w, _)| *w != wd);
                self.log(format!("step {step:02}: close w{wd} -> code={}", r.code));
            }
            CloseKind::Abandon => {
                let r = self
                    .lab
                    .run(&path, &["abandon"], &[("AIGIT_NO_RUNNER", "1")], None);
                self.power_expected_files.retain(|(w, _, _)| *w != wd);
                self.power_expected_changes.retain(|(w, _)| *w != wd);
                self.log(format!("step {step:02}: abandon w{wd} -> code={}", r.code));
            }
            CloseKind::RemoveWorktree => {
                // Keep at least 1 workdir alive for the rest of the scenario.
                let alive_count = self.workdirs.iter().filter(|w| w.alive).count();
                if alive_count <= 1 {
                    let r = self
                        .lab
                        .run(&path, &["close"], &[("AIGIT_NO_RUNNER", "1")], None);
                    self.log(format!(
                        "step {step:02}: close (fallback for last wd) w{wd} -> code={}",
                        r.code
                    ));
                    return;
                }
                self.lab.git(
                    &self.lab.repo(),
                    &["worktree", "remove", "--force", path.to_str().unwrap()],
                );
                self.workdirs[wd].alive = false;
                self.log(format!("step {step:02}: worktree remove w{wd}"));
            }
        }
    }

    fn op_sync(&mut self, step: usize, wd: usize) {
        if !self.workdirs[wd].alive {
            self.log(format!("step {step:02}: sync w{wd} skipped (removed)"));
            return;
        }
        let path = self.wd_path(wd);
        let r = self
            .lab
            .run(&path, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        self.sync_recorded_from_db();
        self.record_main();
        self.log(format!("step {step:02}: sync w{wd} -> code={}", r.code));
    }

    fn op_request_id_replay(&mut self, step: usize, wd: usize) {
        if !self.workdirs[wd].alive {
            return;
        }
        self.edit_private(wd, &format!("reqid{step}"));
        let Ok((change, ver)) = self.publish_wd(wd, false) else {
            return;
        };
        if change.is_empty() || ver.is_empty() {
            return;
        }
        self.req_seq += 1;
        let rid = format!("sim-{}-{}", self.seed, self.req_seq);
        let req = json!({
            "op": "enqueue",
            "change": change,
            "version": ver,
            "message": format!("sim req {rid}"),
            "request_id": rid,
        });
        let r1 = self.lab.request(req.clone());
        let r2 = self.lab.request(req);
        self.log(format!(
            "step {step:02}: request_id replay {rid} -> codes=({},{}) same={}",
            r1.code,
            r2.code,
            r1.json == r2.json
        ));
    }

    /// Run one full recovery pass (mirroring existing tests: reconcile/status,
    /// retry any waiting entries once hook is unblocked, drain queue, sync live workdirs).
    fn run_recovery_pass(&mut self, pass: usize) -> Result<(), String> {
        // 1. Kick status/ls to reconcile main & close gone workdirs.
        let r = self
            .lab
            .run(&self.lab.repo(), &["ls", "--all"], &[("AIGIT_NO_RUNNER", "1")], None);
        if r.code != 0 {
            return Err(format!("recovery pass {pass} `ls --all` failed: {} {}", r.out, r.err));
        }
        self.record_main();

        // 2. Drain queue, retrying any `waiting` entries now that the hook can answer.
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
                break;
            }
            if round == 11 {
                return Err(format!(
                    "recovery pass {pass} did not drain queue after 12 rounds"
                ));
            }
        }
        self.lab.settle();
        self.record_main();

        // 3. Sync every surviving workdir (finishes interrupted merges & re-records power-lost versions).
        let live_paths: Vec<(usize, PathBuf)> = self
            .workdirs
            .iter()
            .enumerate()
            .filter(|(_, w)| w.alive)
            .map(|(i, w)| (i, w.path.clone()))
            .collect();
        for (i, path) in live_paths {
            let sr = self
                .lab
                .run(&path, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
            if sr.code != 0 {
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

    fn verify_power_cut_expectations(&self) -> Result<(), String> {
        for (wd, file, expected_marker) in &self.power_expected_files {
            if !self.workdirs[*wd].alive {
                continue;
            }
            let content = self.lab.read(&self.workdirs[*wd].path, file);
            if !content.contains(expected_marker) {
                return Err(format!(
                    "after power-cut recovery, w{wd}:{file} lost marker {expected_marker:?}: content={content:?}"
                ));
            }
            let ch = self.lab.quiet(&self.workdirs[*wd].path, &["status"])["status"]["change"]
                ["id"]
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

        // Unblock hook so all waiting entries can receive a final answer, then recover twice.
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

        // Verify all 6 independent invariants + power-cut recovery guarantees.
        check_main_first_parent_monotonic(&sim.lab, &sim.main_history)?;
        check_landings_match_main(&sim.lab)?;
        check_recorded_versions_not_lost(&sim.lab, &sim.recorded_versions, &sim.power_lost_commits)?;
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
