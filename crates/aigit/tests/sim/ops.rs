//! Individual operation handlers executed during a randomized scenario.
use crate::rng::{CloseKind, EditTarget, StepOp};
use crate::runner::SimState;
use rusqlite::Connection;
use serde_json::{Value, json};

impl SimState {
    pub fn run_op(&mut self, step: usize, op: &StepOp) {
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
            StepOp::EnqueueReplay { wd } => self.op_enqueue_replay(step, *wd),
        }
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
            self.log(format!(
                "step {step:02}: cancel skipped (no active entries)"
            ));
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
            // Not taken back: the request as it is comes with the error.
            r.json["state"]
                .as_str()
                .or(r.json["data"]["state"].as_str())
                .unwrap_or("")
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
            self.log(format!(
                "step {step:02}: retry skipped (no waiting entries)"
            ));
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
        self.log(format!(
            "step {step:02}: retry entry {id} -> code={}",
            r.code
        ));
    }

    fn op_revert(&mut self, step: usize, pick: usize, by_change: bool) {
        let db = Connection::open(self.lab.data().join("state.db")).unwrap();
        let live_landings: Vec<(String, String)> = db
            .prepare(
                "SELECT tl.main_commit, tl.change_id
                 FROM trunk_landings tl
                 JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
                 WHERE tl.reverted_by IS NULL
                 ORDER BY tl.step_no, tl.batch_ord",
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
        let r = if by_change {
            self.lab.run(
                &self.lab.repo(),
                &["revert", "--no-wait", change],
                &[("AIGIT_NO_RUNNER", "1")],
                None,
            )
        } else {
            self.lab
                .request(json!({"op": "enqueue", "revert": landing}))
        };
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
                let alive_count = self.workdirs.iter().filter(|w| w.alive).count();
                if alive_count <= 1 {
                    let r = self
                        .lab
                        .run(&path, &["close"], &[("AIGIT_NO_RUNNER", "1")], None);
                    self.power_expected_changes.retain(|(w, _)| *w != wd);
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

    fn op_enqueue_replay(&mut self, step: usize, wd: usize) {
        if !self.workdirs[wd].alive {
            return;
        }
        self.edit_private(wd, &format!("replay{step}"));
        let Ok((change, ver)) = self.publish_wd(wd, false) else {
            return;
        };
        if change.is_empty() || ver.is_empty() {
            return;
        }
        self.req_seq += 1;
        let req = json!({
            "op": "enqueue",
            "change": change,
            "version": ver,
            "message": format!("sim req {}-{}", self.seed, self.req_seq),
        });
        let r1 = self.lab.request(req.clone());
        let r2 = self.lab.request(req);
        self.log(format!(
            "step {step:02}: enqueue replay -> codes=({},{}) same={}",
            r1.code,
            r2.code,
            r1.json == r2.json
        ));
    }
}
