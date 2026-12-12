//! Passive observations for traces where an extra `queue` request would change the result.
use crate::model::{ActiveObs, CheckObs, Obs, RuleObs};
use crate::observe::check_eq;
use crate::replay::Replay;
use rusqlite::OptionalExtension;
use serde_json::Value;
use std::collections::BTreeSet;

impl Replay {
    pub fn verify_rules(&self, st: &Value, obs: &Obs, rules: &RuleObs, ctx: &str) {
        let repo = self.lab.repo();
        let attr = self.lab.git(&repo, &["check-attr", "merge", "--", "f"]);
        let driver = if rules.union { "union" } else { "unspecified" };
        assert_eq!(attr, format!("f: merge: {driver}"), "{ctx}");
        for build in &rules.built {
            let sha = self.resolve_sym(&build.commit);
            let blob = self.lab.git(&repo, &["rev-parse", &format!("{sha}:f")]);
            let expected = build
                .f
                .iter()
                .map(|line| format!("{line}\n"))
                .collect::<String>();
            let expected_blob = self.git_stdin(&["hash-object", "--stdin"], &expected);
            check_eq(
                &blob,
                &expected_blob,
                &format!("{}:f {expected:?}", build.commit),
                ctx,
            );
        }
        let mut expected_refs = BTreeSet::new();
        for entry in &obs.queue {
            self.verify_stored_checks(entry, &obs.required, ctx);
            let symbol = entry.candidate.as_ref().unwrap();
            if symbol != &obs.ref_main {
                let sha = self.resolve_sym(symbol);
                expected_refs.insert(format!("refs/aigit/cand/{} {sha}", entry.entry));
            }
        }
        let listing = self.lab.git(
            &repo,
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/aigit/cand/",
            ],
        );
        let actual = listing.lines().map(str::to_owned).collect::<BTreeSet<_>>();
        check_eq(&actual, &expected_refs, "candidate refs", ctx);
        if st["op"] == "enqueue" {
            self.verify_enqueue_reply(st, obs, rules, ctx);
        }
    }

    fn verify_enqueue_reply(&self, st: &Value, obs: &Obs, rules: &RuleObs, ctx: &str) {
        let run = self.last_run.as_ref().unwrap();
        if run.code != 0 {
            return;
        }
        let reply = &run.json;
        let id = reply["entry"].as_i64().unwrap();
        if let Some(ch) = st["change"].as_u64() {
            let version = self.resolve_sym(&format!("v:{ch}:{}", st["version"]));
            assert_eq!(reply["version"], version, "{ctx}: requested version");
        } else if let Some(landing) = st["revert"].as_str() {
            assert_eq!(reply["reverts"], self.resolve_sym(landing), "{ctx}: revert");
        } else {
            let to = self.resolve_sym(st["to"].as_str().unwrap());
            let upto = self.resolve_sym(st["expect"]["main"].as_str().unwrap());
            assert_eq!(reply["to"], to, "{ctx}: rollback target");
            assert_eq!(reply["upto"], upto, "{ctx}: rollback bound");
        }
        match obs.step_note.as_str() {
            "enqueued" => assert_eq!(id, rules.attempts.len() as i64, "{ctx}: new entry"),
            "already_queued" | "replaced" => {
                assert!(
                    self.before_cands.contains_key(&id),
                    "{ctx}: reused entry {id}"
                );
            }
            "already_ended" => {
                assert_eq!(
                    reply["main"],
                    self.resolve_sym(&obs.main),
                    "{ctx}: reused main"
                );
                assert!(
                    matches!(reply["state"].as_str(), Some("noop" | "rejected")),
                    "{ctx}: reused outcome"
                );
            }
            "already_landed" => assert_eq!(reply["state"], "landed", "{ctx}"),
            note => panic!("{ctx}: unexpected enqueue disposition {note}"),
        }
        let (state, candidate) = if let Some(e) = obs.queue.iter().find(|e| e.entry == id) {
            (&e.state, &e.candidate)
        } else {
            let e = obs
                .ended
                .iter()
                .find(|e| e.entry == id)
                .unwrap_or_else(|| panic!("{ctx}: unknown reply entry {id}"));
            (&e.state, &e.landed_commit)
        };
        assert_eq!(reply["state"], *state, "{ctx}: enqueue state");
        let sha = candidate.as_deref().map(|s| self.resolve_sym(s));
        assert_eq!(
            reply["candidate"],
            serde_json::json!(sha),
            "{ctx}: enqueue candidate"
        );
        assert_eq!(
            reply["attempts"],
            rules.attempts[id as usize - 1],
            "{ctx}: enqueue attempts"
        );
    }

    fn decision(&self, by: &str, commit: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT decision FROM verdicts WHERE by=?1 AND commit_sha=?2",
                [by, commit],
                |r| r.get(0),
            )
            .optional()
            .unwrap()
    }

    fn verify_stored_checks(&self, entry: &ActiveObs, required: &[String], ctx: &str) {
        let cand = self.resolve_sym(entry.candidate.as_ref().unwrap());
        let ver = entry
            .change
            .zip(entry.version)
            .map(|(ch, v)| self.resolve_sym(&format!("v:{ch}:{v}")));
        let mut checks = Vec::new();
        for by in required {
            let candidate = self.decision(by, &cand);
            let version = ver.as_ref().and_then(|v| self.decision(by, v));
            let mut check = CheckObs {
                by: by.clone(),
                decision: None,
                about: None,
            };
            for d in ["fail", "pass", "pending"] {
                let about = if candidate.as_deref() == Some(d) {
                    "candidate"
                } else if version.as_deref() == Some(d) {
                    "version"
                } else {
                    continue;
                };
                check.decision = Some(d.to_string());
                check.about = Some(about.to_string());
                break;
            }
            checks.push(check);
        }
        let label = format!("entry #{} stored checks", entry.entry);
        check_eq(&checks, &entry.checks, &label, ctx);
    }
}
