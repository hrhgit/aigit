//! Checking real kernel SQLite state, `queue` request replies, and mainline git
//! history against each `QueueV3` model observation.
use crate::common::MAIN;
use crate::model::{ActiveObs, CheckObs, EndedObs, Obs};
use crate::replay::Replay;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

pub fn check_eq<T: PartialEq + Debug>(actual: &T, expected: &T, label: &str, ctx: &str) {
    assert_eq!(
        actual, expected,
        "{ctx}: {label} mismatch\n  model:  {expected:?}\n  kernel: {actual:?}"
    );
}

#[derive(Debug)]
struct DbRow {
    id: i64,
    kind: String,
    change: String,
    version: String,
    reverts: Option<String>,
    target: Option<String>,
    upto: Option<String>,
    candidate: Option<String>,
    main_at: Option<String>,
    outcome: Option<String>,
    reason: String,
    detail: Value,
    attempts: i64,
}

impl Replay {
    fn all_queue_rows(&self) -> Vec<DbRow> {
        let sql = "SELECT id, kind, change_id, version, reverts, target, upto,
                          candidate, main_at, outcome, reason, detail, attempts
                   FROM queue ORDER BY id";
        let mut stmt = self.db.prepare(sql).unwrap();
        stmt.query_map([], |r| {
            let detail_raw: String = r.get(11)?;
            Ok(DbRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                change: r.get(2)?,
                version: r.get(3)?,
                reverts: r.get(4)?,
                target: r.get(5)?,
                upto: r.get(6)?,
                candidate: r.get(7)?,
                main_at: r.get(8)?,
                outcome: r.get(9)?,
                reason: r.get(10)?,
                detail: serde_json::from_str(&detail_raw).unwrap_or(Value::Null),
                attempts: r.get(12)?,
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn db_main(&self) -> String {
        self.db
            .query_row("SELECT value FROM meta WHERE key='last_main'", [], |r| {
                r.get(0)
            })
            .unwrap()
    }

    pub fn verify_step(&mut self, st: &Value, expected: &Obs, ctx: &str) {
        self.verify_step_reply(st, expected, ctx);
        self.verify_db_queue(expected, ctx);
        self.verify_mains_and_closed(expected, ctx);
        self.verify_landings_and_reverted(expected, ctx);
        self.verify_verdict_cleanup(expected, ctx);
        if let Some(rules) = &expected.rules {
            self.verify_rules(st, expected, rules, ctx);
            // Only an explicit queue action may drive a pass in changing-rule traces.
            if st["op"] == "queue" {
                self.verify_queue_reply(&self.last_run.as_ref().unwrap().json, expected, ctx);
            }
        } else {
            self.verify_queue_request(expected, ctx);
        }
    }

    fn verify_step_reply(&self, st: &Value, expected: &Obs, ctx: &str) {
        let Some(run) = &self.last_run else {
            return;
        };
        let note = expected.step_note.as_str();
        if note.starts_with("crashed:") {
            assert_eq!(
                run.code, 86,
                "{ctx}: expected failpoint exit 86, got {}: {}",
                run.code, run.out
            );
            return;
        }
        match note {
            "enqueued" | "already_queued" | "already_landed" | "already_ended" | "replaced"
            | "canceled" | "already_closed" | "reconciled" | "noop" => {
                assert_eq!(
                    run.code, 0,
                    "{ctx}: note={note} failed: {} {}",
                    run.out, run.err
                );
            }
            "closed" => match st["op"].as_str().unwrap() {
                "close" => assert_eq!(run.code, 0, "{ctx}: close failed: {}", run.out),
                "enqueue" => {
                    assert_ne!(run.code, 0, "{ctx}: enqueue on closed should fail");
                    assert_eq!(run.json["error"], "closed", "{ctx}: {}", run.out);
                }
                other => panic!("{ctx}: unexpected op {other} for note closed"),
            },
            "rejected_older" => {
                assert_ne!(run.code, 0, "{ctx}: older version should fail");
                assert_eq!(run.json["error"], "replaced", "{ctx}: {}", run.out);
            }
            "changed_expect" => {
                assert_ne!(run.code, 0, "{ctx}: expect mismatch should fail");
                assert_eq!(run.json["error"], "changed", "{ctx}: {}", run.out);
            }
            "invalid_target" => {
                assert_ne!(run.code, 0, "{ctx}: invalid target should fail");
                let code = run.json["error"].as_str().unwrap_or("");
                assert!(
                    matches!(code, "not_found" | "reverted" | "empty" | "not_on_main"),
                    "{ctx}: unexpected error {code}: {}",
                    run.out
                );
            }
            "ok" => {
                assert_eq!(
                    run.code, 0,
                    "{ctx}: ok step failed: {} {}",
                    run.out, run.err
                );
                if let Some(exp_used) = expected.used {
                    assert_eq!(
                        run.json["used"], exp_used,
                        "{ctx}: verdict used: {}",
                        run.out
                    );
                }
            }
            "advanced" => {
                assert_eq!(run.code, 0, "{ctx}: advance failed: {}", run.out);
                assert_eq!(run.json["advanced"], true, "{ctx}: {}", run.out);
            }
            "already_advanced" => {
                assert_eq!(run.code, 0, "{ctx}: already_advanced failed: {}", run.out);
                assert_eq!(run.json["advanced"], false, "{ctx}: {}", run.out);
            }
            other => panic!("{ctx}: unhandled step_note {other}"),
        }
    }

    fn verify_mains_and_closed(&self, expected: &Obs, ctx: &str) {
        let db_main = self.db_main();
        let ref_main = self.lab.main();
        check_eq(&db_main, &self.resolve_sym(&expected.main), "db main", ctx);
        check_eq(
            &ref_main,
            &self.resolve_sym(&expected.ref_main),
            "ref main",
            ctx,
        );

        let mut stmt = self
            .db
            .prepare("SELECT id FROM changes WHERE state='closed'")
            .unwrap();
        let actual_closed: BTreeSet<usize> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .map(|r| Replay::parse_change_id(&r.unwrap()))
            .collect();
        let exp_closed: BTreeSet<usize> = expected.closed.iter().copied().collect();
        check_eq(&actual_closed, &exp_closed, "closed changes", ctx);
    }

    fn verify_db_queue(&mut self, expected: &Obs, ctx: &str) {
        let rows = self.all_queue_rows();
        let active: Vec<&DbRow> = rows.iter().filter(|r| r.outcome.is_none()).collect();
        let ended: Vec<&DbRow> = rows.iter().filter(|r| r.outcome.is_some()).collect();

        let got_ids: Vec<i64> = active.iter().map(|r| r.id).collect();
        let exp_ids: Vec<i64> = expected.queue.iter().map(|e| e.entry).collect();
        check_eq(&got_ids, &exp_ids, "active queue order", ctx);
        let got_ended_ids: BTreeSet<i64> = ended.iter().map(|r| r.id).collect();
        let exp_ended_ids: BTreeSet<i64> = expected.ended.iter().map(|e| e.entry).collect();
        check_eq(&got_ended_ids, &exp_ended_ids, "ended entry ids", ctx);
        if let Some(rules) = &expected.rules {
            let attempts: Vec<_> = rows.iter().map(|r| r.attempts).collect();
            check_eq(&attempts, &rules.attempts, "attempts by entry", ctx);
        }
        let ended_map: BTreeMap<i64, &DbRow> = ended.into_iter().map(|r| (r.id, r)).collect();
        for (row, exp) in active.iter().zip(&expected.queue) {
            self.capture_candidate(row, exp.candidate.as_deref(), ctx);
        }
        for exp in &expected.ended {
            let row = ended_map[&exp.entry];
            self.capture_candidate(row, exp.landed_commit.as_deref(), ctx);
            if exp.state == "rejected"
                && exp.reason.as_deref() == Some("hook")
                && let Some(sym) = exp.candidate.as_deref()
                && !self.sym_to_sha.contains_key(sym)
            {
                let sha = row.detail["candidate"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{ctx}: missing hook detail.candidate for {sym}"));
                self.record_sym(sym, sha);
                if !self.tracked_cands.iter().any(|s| s == sha) {
                    self.tracked_cands.push(sha.to_string());
                }
            }
        }
        for (row, exp) in active.iter().zip(&expected.queue) {
            self.verify_active_row(row, exp, ctx);
        }
        for exp in &expected.ended {
            self.verify_ended_row(ended_map[&exp.entry], exp, ctx);
        }
    }

    fn capture_candidate(&mut self, row: &DbRow, symbol: Option<&str>, ctx: &str) {
        if let Some(sym) = symbol {
            let sha = row
                .candidate
                .as_ref()
                .unwrap_or_else(|| panic!("{ctx}: missing {sym}"));
            self.record_sym(sym, sha);
            if !self.tracked_cands.contains(sha) {
                self.tracked_cands.push(sha.clone());
            }
        }
    }

    fn verify_active_row(&self, row: &DbRow, exp: &ActiveObs, ctx: &str) {
        let ectx = format!("{ctx} entry #{}", exp.entry);
        check_eq(&row.kind, &exp.kind, "kind", &ectx);
        self.verify_kind_fields(
            row,
            exp.change,
            exp.version,
            exp.reverts.as_deref(),
            exp.to.as_deref(),
            exp.upto.as_deref(),
            &ectx,
        );
        let exp_cand = exp.candidate.as_deref().map(|s| self.resolve_sym(s));
        let exp_main = exp.main.as_deref().map(|s| self.resolve_sym(s));
        check_eq(&row.candidate, &exp_cand, "candidate", &ectx);
        check_eq(&row.main_at, &exp_main, "main_at", &ectx);

        let before = self.before_cands.get(&exp.entry);
        let actual_rebuilt = matches!(
            (before, &row.candidate),
            (Some((Some(prev_c), prev_m)), Some(cur_c))
                if (prev_c, prev_m.as_deref()) != (cur_c, row.main_at.as_deref())
        );
        check_eq(&actual_rebuilt, &exp.rebuilt, "candidate rebuilt", &ectx);
    }

    fn verify_ended_row(&self, row: &DbRow, exp: &EndedObs, ctx: &str) {
        let ectx = format!("{ctx} ended #{}", exp.entry);
        check_eq(&row.kind, &exp.kind, "kind", &ectx);
        self.verify_kind_fields(
            row,
            exp.change,
            exp.version,
            exp.reverts.as_deref(),
            exp.to.as_deref(),
            exp.upto.as_deref(),
            &ectx,
        );
        check_eq(
            &row.outcome.as_deref(),
            &Some(exp.state.as_str()),
            "outcome",
            &ectx,
        );

        let exp_cand = exp.candidate.as_deref().map(|s| self.resolve_sym(s));
        let exp_main = exp.main.as_deref().map(|s| self.resolve_sym(s));
        if exp.state == "landed" {
            check_eq(&row.candidate, &exp_cand, "ended candidate", &ectx);
        } else {
            // Non-landing endings clear `queue.candidate` to NULL; for `rejected/hook`,
            // the candidate SHA is preserved in `detail["candidate"]` (`formal/` untouched).
            check_eq(&row.candidate, &None, "ended candidate cleared", &ectx);
            if exp.state == "rejected" && exp.reason.as_deref() == Some("hook") {
                check_eq(
                    &row.detail["candidate"].as_str().map(str::to_string),
                    &exp_cand,
                    "rejected hook detail.candidate",
                    &ectx,
                );
            }
        }
        check_eq(&row.main_at, &exp_main, "ended main_at", &ectx);
        if let Some(landed) = exp.landed_commit.as_deref() {
            check_eq(
                &row.candidate,
                &Some(self.resolve_sym(landed)),
                "landed_commit",
                &ectx,
            );
        }
        match exp.state.as_str() {
            "rejected" => {
                let exp_reason = exp.reason.as_deref().unwrap_or("");
                check_eq(&row.reason.as_str(), &exp_reason, "reject reason", &ectx);
                if self.shared_file && exp_reason == "conflict" {
                    check_eq(&row.detail["paths"], &json!(["f"]), "conflict paths", &ectx);
                }
                if exp_reason == "hook" {
                    check_eq(
                        &row.detail["by"].as_str(),
                        &exp.detail.as_deref(),
                        "hook detail.by",
                        &ectx,
                    );
                }
            }
            "noop" => check_eq(&row.reason.as_str(), &"empty", "noop reason", &ectx),
            "landed" => check_eq(&row.reason.as_str(), &"", "landed reason", &ectx),
            "canceled" => assert!(
                matches!(row.reason.as_str(), "canceled" | "closed"),
                "{ectx}: unexpected cancel reason {}",
                row.reason
            ),
            other => panic!("{ectx}: unknown ended state {other}"),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_kind_fields(
        &self,
        row: &DbRow,
        change: Option<usize>,
        version: Option<usize>,
        reverts: Option<&str>,
        to: Option<&str>,
        upto: Option<&str>,
        ctx: &str,
    ) {
        match row.kind.as_str() {
            "land" => {
                let (ch, ver) = (change.unwrap(), version.unwrap());
                check_eq(&row.change, &Replay::change_id(ch), "change", ctx);
                check_eq(
                    &row.version,
                    &self.resolve_sym(&format!("v:{ch}:{ver}")),
                    "version",
                    ctx,
                );
            }
            "revert" => {
                let rev = self.resolve_sym(reverts.unwrap());
                check_eq(&row.reverts, &Some(rev), "reverts", ctx);
            }
            "rollback" => {
                check_eq(&row.target, &Some(self.resolve_sym(to.unwrap())), "to", ctx);
                check_eq(
                    &row.upto,
                    &Some(self.resolve_sym(upto.unwrap())),
                    "upto",
                    ctx,
                );
            }
            other => panic!("{ctx}: unknown kind {other}"),
        }
    }

    fn verify_landings_and_reverted(&self, expected: &Obs, ctx: &str) {
        let mut stmt = self
            .db
            .prepare(
                "SELECT tl.main_commit, tl.change_id, tl.version
                 FROM trunk_landings tl
                 JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
                 ORDER BY tl.step_no, tl.batch_ord",
            )
            .unwrap();
        let actual_landings: Vec<(String, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let exp_landings: Vec<(String, String, String)> = expected
            .landings
            .iter()
            .map(|l| {
                (
                    self.resolve_sym(&l.commit),
                    Replay::change_id(l.change),
                    self.resolve_sym(&format!("v:{}:{}", l.change, l.version)),
                )
            })
            .collect();
        check_eq(&actual_landings, &exp_landings, "landings", ctx);

        let mut stmt = self
            .db
            .prepare(
                "SELECT tl.main_commit
                 FROM trunk_landings tl
                 JOIN versions v ON v.commit_sha=tl.version AND v.change_id=tl.change_id
                 WHERE tl.reverted_by IS NOT NULL",
            )
            .unwrap();
        let actual_rev: BTreeSet<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let exp_rev: BTreeSet<String> = expected
            .reverted
            .iter()
            .map(|s| self.resolve_sym(s))
            .collect();
        check_eq(&actual_rev, &exp_rev, "reverted", ctx);
    }

    /// Dropped/stale candidates never retain verdicts in SQLite; landed candidates keep theirs.
    fn verify_verdict_cleanup(&self, expected: &Obs, ctx: &str) {
        let keep: BTreeSet<String> = expected
            .queue
            .iter()
            .filter_map(|e| e.candidate.as_deref().map(|s| self.resolve_sym(s)))
            .chain(
                expected
                    .ended
                    .iter()
                    .filter(|e| e.state == "landed")
                    .filter_map(|e| e.landed_commit.as_deref().map(|s| self.resolve_sym(s))),
            )
            .collect();
        for cand in &self.tracked_cands {
            if keep.contains(cand) {
                continue;
            }
            let n: i64 = self
                .db
                .query_row(
                    "SELECT COUNT(*) FROM verdicts WHERE commit_sha=?1",
                    [cand],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(
                n, 0,
                "{ctx}: stale/non-landed candidate {cand} still has {n} verdicts"
            );
        }
    }

    /// `op: "queue"` computes the exact `state` and `checks` of every active entry.
    fn verify_queue_request(&self, expected: &Obs, ctx: &str) {
        if expected.main != expected.ref_main {
            // `op: "queue"` reconciles `refs/aigit/main` and runs `pass` before reading,
            // so calling it right after a crash step (`pass_at:0` / `advance_ref`) where
            // `refs/aigit/main` is ahead of SQLite would reconcile before the next trace
            // step tests recovery. DB state was already verified above.
            return;
        }
        let res = self.lab.request(json!({"op": "queue"}));
        assert_eq!(res.code, 0, "{ctx}: op queue failed: {}", res.out);
        self.verify_queue_reply(&res.json, expected, ctx);
    }

    fn verify_queue_reply(&self, reply: &Value, expected: &Obs, ctx: &str) {
        let entries = reply["entries"].as_array().unwrap();
        assert_eq!(
            entries.len(),
            expected.queue.len(),
            "{ctx}: queue len: {reply}"
        );
        for (got, exp) in entries.iter().zip(&expected.queue) {
            let ectx = format!("{ctx} op:queue #{}", exp.entry);
            check_eq(&got["entry"].as_i64().unwrap(), &exp.entry, "entry", &ectx);
            if let Some(rules) = &expected.rules {
                assert_eq!(
                    got["attempts"],
                    rules.attempts[exp.entry as usize - 1],
                    "{ectx}"
                );
                assert_eq!(
                    got["candidate"],
                    self.resolve_sym(exp.candidate.as_ref().unwrap()),
                    "{ectx}"
                );
            }
            check_eq(
                &got["state"].as_str().unwrap(),
                &exp.state.as_str(),
                "state",
                &ectx,
            );
            let got_checks: Vec<CheckObs> = got["checks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| CheckObs {
                    by: c["by"].as_str().unwrap().to_string(),
                    decision: c["decision"].as_str().map(str::to_string),
                    about: c["about"].as_str().map(str::to_string),
                })
                .collect();
            let got_req: Vec<&str> = got_checks.iter().map(|c| c.by.as_str()).collect();
            let exp_req: Vec<&str> = expected.required.iter().map(String::as_str).collect();
            check_eq(&got_req, &exp_req, "required checks", &ectx);
            check_eq(&got_checks, &exp.checks, "checks", &ectx);
        }
    }

    /// Final `refs/aigit/main` first-parent history contains the exact landed
    /// versions, in exact order and count.
    pub fn verify_main_history(&self, last: &Obs, ctx: &str) {
        let range = format!("{}..{MAIN}", self.init_sha);
        let log = self.lab.git(
            &self.lab.repo(),
            &[
                "log",
                "--first-parent",
                "--reverse",
                "--format=%H%n%B%x00",
                &range,
            ],
        );
        let mut landed_on_main: Vec<(String, String)> = Vec::new();
        for rec in log.split('\0') {
            let rec = rec.trim();
            if rec.is_empty() {
                continue;
            }
            let (sha, body) = rec.split_once('\n').unwrap_or((rec, ""));
            let mut version = None;
            for line in body.lines() {
                if let Some(v) = line.strip_prefix("Aigit-Version: ") {
                    version = Some(v.trim().to_string());
                }
            }
            if let Some(v) = version {
                landed_on_main.push((sha.to_string(), v));
            }
        }
        let exp: Vec<(String, String)> = last
            .landings
            .iter()
            .map(|l| {
                (
                    self.resolve_sym(&l.commit),
                    self.resolve_sym(&format!("v:{}:{}", l.change, l.version)),
                )
            })
            .collect();
        check_eq(
            &landed_on_main,
            &exp,
            "mainline landed versions & order",
            ctx,
        );
    }
}
