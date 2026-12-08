//! Reading what the kernel did, and checking it against the model. The
//! queue and the events are read straight from the database: a command
//! that reads them would, on its way out, say alarms and start runners of
//! its own, and hide whether the runner did.
use crate::common::MAIN;
use crate::replay::{ActiveObs, Obs, Replay};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Debug;

pub fn check_eq<T: PartialEq + Debug>(actual: &T, expected: &T, label: &str, ctx: &str) {
    assert_eq!(
        actual, expected,
        "{ctx}: {label} mismatch\n  model:  {expected:?}\n  kernel: {actual:?}"
    );
}

const IN_LINE: [&str; 4] = ["queued", "asking", "landing", "waiting"];

impl Replay {
    /// Every event so far, oldest first: kind, change, data, seq.
    fn events(&self) -> Vec<(String, Option<String>, Value, i64)> {
        let sql = "SELECT kind, change_id, data, seq FROM events ORDER BY seq";
        let mut stmt = self.db.prepare(sql).unwrap();
        let rows = stmt.query_map([], |r| {
            let data: String = r.get(2)?;
            Ok((
                r.get(0)?,
                r.get(1)?,
                serde_json::from_str(&data).unwrap_or(Value::Null),
                r.get(3)?,
            ))
        });
        rows.unwrap().map(Result::unwrap).collect()
    }

    fn tally(&self, ctx: &str) -> (Obs, BTreeMap<usize, usize>, BTreeMap<usize, usize>) {
        let mut obs = Obs::default();
        let (mut alarms, mut waits) = (BTreeMap::new(), BTreeMap::new());
        for (kind, change, data, _) in self.events() {
            if kind == "landed" {
                if let Some(mid) = change.and_then(|c| usize::from_str_radix(&c, 16).ok())
                    && self.to_entry.contains_key(&mid)
                {
                    obs.landed.push(mid);
                }
                continue;
            }
            let entry = data["entry"].as_i64();
            let Some(&mid) = entry.and_then(|e| self.to_model.get(&e)) else {
                continue;
            };
            match kind.as_str() {
                "rejected" => match data["reason"].as_str().unwrap_or("") {
                    "hook" => obs.rejected_hook.push(mid),
                    "main_moved" => obs.rejected_moved.push(mid),
                    "conflict" => obs.dropped.push(mid),
                    other => panic!("{ctx}: unexpected reject reason {other}: {data}"),
                },
                "canceled" => obs.canceled.push(mid),
                "queue_alarm" => {
                    obs.alarmed.push(mid);
                    *alarms.entry(mid).or_insert(0) += 1;
                }
                "enqueued" if data["reask"] == true => {
                    assert_eq!(data["retry"], true, "{ctx}: reask missing retry");
                    obs.reasked.push(mid);
                }
                "waiting" => {
                    obs.waited.push(mid);
                    *waits.entry(mid).or_insert(0) += 1;
                }
                _ => {}
            }
        }
        (obs, alarms, waits)
    }

    fn observe(&self, ctx: &str) -> Obs {
        let (mut obs, alarms, waits) = self.tally(ctx);
        let sql = "SELECT id, state, attempts FROM queue ORDER BY id";
        let mut stmt = self.db.prepare(sql).unwrap();
        let rows: Vec<(i64, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (id, state, attempts) in rows {
            if !IN_LINE.contains(&state.as_str()) {
                continue;
            }
            let mid = self.to_model[&id];
            assert!(
                matches!(state.as_str(), "queued" | "waiting"),
                "{ctx}: #{mid} {state}"
            );
            let al_n = alarms.get(&mid).copied().unwrap_or(0);
            assert!(al_n <= 1, "{ctx}: entry #{mid} alarmed {al_n} times");
            obs.q.push(ActiveObs {
                id: mid,
                state,
                attempts,
                alarmed: al_n > 0,
                p: waits.get(&mid).copied().unwrap_or(0),
            });
        }
        obs
    }

    pub fn verify(&mut self, expected: &Obs, ctx: &str) {
        let actual = self.observe(ctx);
        check_eq(&actual.q, &expected.q, "active queue", ctx);
        for (label, got, exp) in [
            ("landed", &actual.landed, &expected.landed),
            (
                "rejected_hook",
                &actual.rejected_hook,
                &expected.rejected_hook,
            ),
            (
                "rejected_moved",
                &actual.rejected_moved,
                &expected.rejected_moved,
            ),
            ("dropped", &actual.dropped, &expected.dropped),
            ("canceled", &actual.canceled, &expected.canceled),
            ("queue_alarm events", &actual.alarmed, &expected.alarmed),
            ("reask events", &actual.reasked, &expected.reasked),
            ("waiting events", &actual.waited, &expected.waited),
        ] {
            check_eq(got, exp, label, ctx);
        }
        self.verify_rows(expected, ctx);
        self.verify_new_events(ctx);
        self.verify_status(expected, ctx);
    }

    /// What each request carries in the state it is in, and how it ended.
    fn verify_rows(&self, expected: &Obs, ctx: &str) {
        for &(mid, attempts) in &expected.done_attempts {
            let row = self.row(self.to_entry[&mid]);
            assert_eq!(row["attempts"], attempts, "{ctx}: #{mid} attempts {row}");
        }
        for (ids, state, reason) in [
            (&expected.landed, "landed", ""),
            (&expected.rejected_hook, "rejected", "hook"),
            (&expected.rejected_moved, "rejected", "main_moved"),
            (&expected.dropped, "rejected", "conflict"),
            (&expected.canceled, "canceled", "canceled"),
        ] {
            for &mid in ids {
                let row = self.row(self.to_entry[&mid]);
                assert_eq!(
                    (row["state"].as_str(), row["reason"].as_str()),
                    (Some(state), Some(reason)),
                    "{ctx}: #{mid} {row}"
                );
            }
        }
        for e in &expected.q {
            let row = self.row(self.to_entry[&e.id]);
            if e.state == "queued" {
                // Nothing of an earlier ask is kept (`queue/state.rs`).
                let cleared = (
                    &row["reason"],
                    &row["detail"],
                    &row["candidate"],
                    &row["main_at"],
                );
                let none = (&Value::from(""), &Value::Null, &Value::Null, &Value::Null);
                assert_eq!(cleared, none, "{ctx}: #{} {row}", e.id);
            } else {
                assert_eq!(row["reason"], "hook", "{ctx}: #{} {row}", e.id);
                assert_eq!(
                    row["detail"]["message"], "golden wait",
                    "{ctx}: #{} {row}",
                    e.id
                );
                assert!(row["candidate"].is_string(), "{ctx}: #{} {row}", e.id);
            }
        }
    }

    /// What the events said since the last step: every `queue_alarm` in full.
    fn verify_new_events(&mut self, ctx: &str) {
        for (kind, change, data, seq) in self.events() {
            if seq <= self.seen_seq {
                continue;
            }
            self.seen_seq = seq;
            if kind != "queue_alarm" {
                continue;
            }
            let mid = self.to_model[&data["entry"].as_i64().unwrap()];
            assert_eq!(change, Some(Replay::change_id(mid)), "{ctx}: {data}");
            self.check_alarm(mid, &data, ctx);
        }
    }

    /// One alarm, from an event or from `status`: about request `mid`.
    fn check_alarm(&self, mid: usize, a: &Value, ctx: &str) {
        let state = a["state"].as_str().unwrap_or("");
        assert!(IN_LINE.contains(&state), "{ctx}: alarm {a}");
        assert!(
            a["waited"].as_i64().unwrap() >= self.cfg_alarm,
            "{ctx}: alarm {a}"
        );
        assert!(
            a["ahead"].is_i64() && a["enqueued"].is_i64(),
            "{ctx}: alarm {a}"
        );
        let version = a["version"].as_str().unwrap_or("");
        assert!(
            self.versions[&mid].iter().any(|v| v == version),
            "{ctx}: alarm {a}"
        );
        // The file in `hooks/` speaks for itself: no `by`.
        assert!(a["by"].is_null(), "{ctx}: alarm {a}");
        let said = match state {
            "waiting" => Value::from("golden wait"),
            _ => Value::Null,
        };
        assert_eq!(a["message"], said, "{ctx}: alarm {a}");
    }

    /// `aigit status` lists the requests in line too long; on its way out
    /// it says nothing new: the runner said it already.
    fn verify_status(&mut self, expected: &Obs, ctx: &str) {
        let said = self
            .lab
            .quiet(&self.lab.repo(), &["status", "--no-plugins"]);
        let status_alarms = said["queue_alarms"].as_array().cloned().unwrap();
        let exp: Vec<_> = expected
            .q
            .iter()
            .enumerate()
            .filter(|(_, e)| e.alarmed)
            .map(|(i, e)| (e.id, i as i64, e.state.as_str()))
            .collect();
        let mut got = vec![];
        for a in &status_alarms {
            let entry = a["entry"].as_i64().unwrap();
            let mid = self.to_model[&entry];
            self.check_alarm(mid, a, ctx);
            let row = self.row(entry);
            assert_eq!(
                (&a["version"], &a["enqueued"]),
                (&row["version"], &row["enqueued"]),
                "{ctx}: {a}"
            );
            assert_eq!(a["change"], Replay::change_id(mid), "{ctx}: {a}");
            got.push((
                mid,
                a["ahead"].as_i64().unwrap(),
                a["state"].as_str().unwrap(),
            ));
        }
        check_eq(&got, &exp, "status queue_alarms", ctx);
        let later = self.events().into_iter().filter(|e| e.3 > self.seen_seq);
        let raised: Vec<_> = later.filter(|e| e.0 == "queue_alarm").collect();
        assert!(
            raised.is_empty(),
            "{ctx}: alarms the runner did not say: {raised:?}"
        );
    }

    /// Main has each landed request's last version, once, in the order the
    /// model landed them, and no other version.
    pub fn verify_main_history(&self, expected: &Obs, ctx: &str) {
        let log = self.lab.git(
            &self.lab.repo(),
            &["log", "--first-parent", "--reverse", "--format=%B", MAIN],
        );
        let on_main: Vec<&str> = log
            .lines()
            .filter_map(|l| l.strip_prefix("Aigit-Version: "))
            .collect();
        let landed: Vec<&str> = expected
            .landed
            .iter()
            .map(|mid| self.versions[mid].last().unwrap().as_str())
            .collect();
        check_eq(&on_main, &landed, "versions on main, in order", ctx);
    }
}
