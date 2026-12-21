//! Version-targeted verdicts when a custom Git merge driver turns a pending
//! `land` from new content into a main-identical `noop` (`version_noop_unused`).
use super::common::Lab;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;

struct DriverFixture {
    lab: Lab,
    first_entry: i64,
    main_before: String,
    main_commits_before: usize,
    change: String,
    v1: String,
    v2: String,
    v2_seq: i64,
    entry_id: i64,
    cand_v2: String,
    peer_change: String,
    peer_ver: String,
    peer_entry_id: i64,
    cand_peer: String,
    fp_initial: String,
}

impl DriverFixture {
    fn new(name: &str) -> Self {
        let mut lab = Lab::new(name);
        lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
        lab.no_follow();

        let repo = lab.repo();
        lab.git(&repo, &["config", "merge.keep-ours.driver", "true"]);
        lab.git(&repo, &["config", "merge.take-main.driver", "cat %B > %A"]);
        fs::write(repo.join(".git/info/attributes"), "f.txt merge=keep-ours\n").unwrap();

        let first = lab.connect("first");
        let next = lab.connect("next");
        let peer = lab.connect("peer");

        let (first_entry, main_before, main_commits_before) = land_first_change(&lab, &first);
        lab.name_plugin("aigit.preLand", "gate");

        let (change, v1, v2, v2_seq, entry_id, cand_v2) =
            queue_two_version_change(&lab, &next, &main_before);
        let (peer_change, peer_ver, peer_entry_id, cand_peer) =
            queue_peer_change(&lab, &peer, &cand_v2);

        let main_info = ask(&lab, json!({"op": "main"}));
        assert_eq!(main_info["wanted"], 2, "{main_info}");
        let fp_initial = main_info["merge_rules"].as_str().unwrap().to_string();

        Self {
            lab,
            first_entry,
            main_before,
            main_commits_before,
            change,
            v1,
            v2,
            v2_seq,
            entry_id,
            cand_v2,
            peer_change,
            peer_ver,
            peer_entry_id,
            cand_peer,
            fp_initial,
        }
    }

    fn ask(&self, req: Value) -> Value {
        ask(&self.lab, req)
    }

    fn vote(&self, by: &str, commit: &str, decision: Value) -> Value {
        self.ask(json!({
            "op": "verdict",
            "by": by,
            "commit": commit,
            "decision": decision,
        }))
    }

    fn passive_queue(&self, change: &str) -> Value {
        self.ask(json!({"op": "changes", "ids": [change], "with": ["queue"]}))["changes"][0]
            ["queue"]
            .clone()
    }

    fn cand_ref(&self, id: i64) -> Option<String> {
        let (code, out) = self.lab.git_code(
            &self.lab.repo(),
            &["rev-parse", "--verify", &format!("refs/aigit/cand/{id}")],
        );
        (code == 0).then_some(out)
    }

    fn verdict(&self, by: &str, commit: &str) -> Option<String> {
        crate::common::native_json_rows(&self.lab, 26)
            .into_iter()
            .find_map(|(key, value)| {
                let parts = crate::common::native_key_texts(&key, 2);
                (parts[0] == commit && parts[1] == by).then(|| {
                    match value["decision"].as_str().unwrap() {
                        "Pass" => "pass".to_owned(),
                        "Fail" => "fail".to_owned(),
                        "Pending" => "pending".to_owned(),
                        other => other.to_owned(),
                    }
                })
            })
    }

    fn verdict_count(&self, commit: &str) -> i64 {
        crate::common::native_json_rows(&self.lab, 26)
            .into_iter()
            .filter(|(key, _)| crate::common::native_key_texts(key, 2)[0] == commit)
            .count() as i64
    }

    fn set_attrs(&self, attrs: &str) {
        fs::write(self.lab.repo().join(".git/info/attributes"), attrs).unwrap();
    }

    /// Observe rule switch via ordinary `op: "main"` read without running `pass`,
    /// asserting both pending candidates stay untouched prior to `op: "verdict"`.
    fn read_main_after_rule_switch(&self, expected_state: &str) {
        let m = self.ask(json!({"op": "main"}));
        assert_eq!(m["main"], self.main_before, "{m}");
        assert_ne!(
            m["merge_rules"].as_str().unwrap(),
            self.fp_initial,
            "rule switch must change merge_rules: {m}"
        );
        assert_eq!(m["wanted"], 2, "ordinary main read must not run pass: {m}");

        let target_q = self.passive_queue(&self.change);
        assert_eq!(target_q["entry"], self.entry_id, "{target_q}");
        assert_eq!(target_q["state"], expected_state, "{target_q}");
        assert_eq!(target_q["candidate"], self.cand_v2, "{target_q}");
        assert_eq!(target_q["attempts"], 1, "{target_q}");
        assert_eq!(
            self.cand_ref(self.entry_id).as_deref(),
            Some(self.cand_v2.as_str())
        );

        let peer_q = self.passive_queue(&self.peer_change);
        assert_eq!(peer_q["entry"], self.peer_entry_id, "{peer_q}");
        assert_eq!(peer_q["state"], "queued", "{peer_q}");
        assert_eq!(peer_q["candidate"], self.cand_peer, "{peer_q}");
        assert_eq!(peer_q["attempts"], 1, "{peer_q}");
        assert_eq!(
            self.cand_ref(self.peer_entry_id).as_deref(),
            Some(self.cand_peer.as_str())
        );
        assert_eq!(self.lab.count("noop", Some(&self.change)), 0);
    }

    fn assert_ended_noop_and_kept_peers(&self) {
        assert_eq!(self.lab.main(), self.main_before);
        assert_eq!(self.lab.commits_on_main(), self.main_commits_before);
        assert_eq!(self.lab.main_line("f.txt", 2), "from-first");

        let ended = self.passive_queue(&self.change);
        assert_eq!(ended["entry"], self.entry_id, "{ended}");
        assert_eq!(ended["state"], "noop", "{ended}");
        assert_eq!(ended["reason"], "empty", "{ended}");
        assert_eq!(ended["version"], self.v2, "{ended}");
        assert!(ended["candidate"].is_null(), "{ended}");
        assert_eq!(ended["main"], self.main_before, "{ended}");
        assert_eq!(ended["attempts"], 1, "{ended}");
        assert_eq!(self.cand_ref(self.entry_id), None);
        assert_eq!(self.verdict_count(&self.cand_v2), 0);
        assert_eq!(self.lab.count("candidate", Some(&self.change)), 1);
        assert_eq!(self.lab.count("rejected", Some(&self.change)), 0);
        assert_eq!(self.lab.count("landed", Some(&self.change)), 0);

        let noops: Vec<_> = self
            .lab
            .events()
            .into_iter()
            .filter(|e| e["kind"] == "noop" && e["change"] == self.change)
            .collect();
        assert_eq!(noops.len(), 1, "{noops:?}");
        assert_eq!(noops[0]["data"]["entry"], self.entry_id, "{noops:?}");
        assert_eq!(noops[0]["data"]["kind"], "land", "{noops:?}");
        assert_eq!(noops[0]["data"]["version"], self.v2, "{noops:?}");
        assert_eq!(noops[0]["data"]["reason"], "empty", "{noops:?}");
        assert_eq!(
            noops[0]["data"]["detail"]["main"], self.main_before,
            "{noops:?}"
        );

        let peer_now = self.passive_queue(&self.peer_change);
        assert_eq!(peer_now["entry"], self.peer_entry_id, "{peer_now}");
        assert_eq!(peer_now["state"], "queued", "{peer_now}");
        assert_eq!(peer_now["candidate"], self.cand_peer, "{peer_now}");
        assert_eq!(peer_now["attempts"], 1, "{peer_now}");
        assert_eq!(self.lab.count("candidate", Some(&self.peer_change)), 1);
        assert_eq!(
            self.cand_ref(self.peer_entry_id).as_deref(),
            Some(self.cand_peer.as_str())
        );

        let first_hist = self.lab.entry(self.first_entry);
        assert_eq!(first_hist["state"], "landed", "{first_hist}");
        assert_eq!(first_hist["candidate"], self.main_before, "{first_hist}");
    }
}

fn ask(lab: &Lab, req: Value) -> Value {
    let r = lab.request(req);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    r.json
}

fn publish_sha(lab: &Lab, dir: &Path) -> String {
    lab.quiet(dir, &["publish"])["published"]
        .as_str()
        .unwrap()
        .to_string()
}

fn land_first_change(lab: &Lab, first: &Path) -> (i64, String, usize) {
    lab.set_line(first, "f.txt", 2, "from-first");
    let ver = publish_sha(lab, first);
    let landed = ask(
        lab,
        json!({"op": "enqueue", "change": lab.change(first), "version": ver}),
    );
    assert_eq!(landed["state"], "landed", "{landed}");
    let entry = landed["entry"].as_i64().unwrap();
    let main_before = lab.main();
    let commits_before = lab.commits_on_main();
    assert_eq!(lab.main_line("f.txt", 2), "from-first");
    (entry, main_before, commits_before)
}

fn queue_two_version_change(
    lab: &Lab,
    next: &Path,
    main_before: &str,
) -> (String, String, String, i64, i64, String) {
    lab.set_line(next, "f.txt", 2, "next-v1");
    let v1 = publish_sha(lab, next);
    let change = lab.change(next);
    lab.set_line(next, "f.txt", 2, "next-v2");
    let v2 = publish_sha(lab, next);

    let queued = ask(
        lab,
        json!({"op": "enqueue", "change": change, "version": v2}),
    );
    assert_eq!(queued["state"], "queued", "{queued}");
    assert_eq!(queued["version"], v2, "{queued}");
    assert_eq!(queued["attempts"], 1, "{queued}");
    let entry_id = queued["entry"].as_i64().unwrap();
    let cand_v2 = queued["candidate"].as_str().unwrap().to_string();
    assert_ne!(v1, v2);
    assert_ne!(cand_v2, v2);
    assert_ne!(cand_v2, v1);
    assert_ne!(cand_v2, main_before);
    let cand_f = lab.git(&lab.repo(), &["show", &format!("{cand_v2}:f.txt")]);
    assert_eq!(cand_f.lines().nth(1), Some("next-v2"));

    let versions = ask(
        lab,
        json!({"op": "changes", "ids": [change], "with": ["versions"]}),
    )["changes"][0]["versions"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert_eq!(versions[0]["commit"], v1);
    assert_eq!(versions[0]["seq"], 1);
    assert_eq!(versions[1]["commit"], v2);
    let v2_seq = versions[1]["seq"].as_i64().unwrap();
    assert_eq!(v2_seq, 2);

    (change, v1, v2, v2_seq, entry_id, cand_v2)
}

fn queue_peer_change(lab: &Lab, peer: &Path, cand_v2: &str) -> (String, String, i64, String) {
    lab.write(peer, "g.txt", "from-peer\n");
    let peer_ver = publish_sha(lab, peer);
    let peer_change = lab.change(peer);
    let peer_q = ask(
        lab,
        json!({"op": "enqueue", "change": peer_change, "version": peer_ver}),
    );
    assert_eq!(peer_q["state"], "queued", "{peer_q}");
    assert_eq!(peer_q["attempts"], 1, "{peer_q}");
    let peer_entry_id = peer_q["entry"].as_i64().unwrap();
    let cand_peer = peer_q["candidate"].as_str().unwrap().to_string();
    assert_ne!(cand_peer, peer_ver);
    assert_ne!(cand_peer, cand_v2);
    (peer_change, peer_ver, peer_entry_id, cand_peer)
}

// Lean `version_noop_unused`: 当待审 land 的自定义合并驱动从产出新内容切为与主干一致的
// noop，先经普通 `op: "main"` 观测新规则（不提前跑 pass），再给版本提交（而非候选提交）
// 发 pass/fail/pending/null verdict：目标条目应重判为 noop、返回 used=false、清掉旧
// 候选及候选结论、保留版本结论语义与不相关的在排候选及历史。
#[test]
fn version_verdict_rechecks_pending_land_to_noop_and_reports_unused() {
    for decision in [json!("pass"), json!("fail"), json!("pending"), Value::Null] {
        let tag = decision.as_str().unwrap_or("null");
        let f = DriverFixture::new(&format!("ver-noop-{tag}"));

        // Attach a candidate-level verdict to verify cleanup happens on recheck, not on `main`.
        assert_eq!(f.vote("aux", &f.cand_v2, json!("pass"))["used"], true);
        assert_eq!(f.verdict_count(&f.cand_v2), 1);

        let expected_before = if decision.is_null() {
            assert_eq!(f.vote("gate", &f.v2, json!("pending"))["used"], true);
            assert_eq!(f.verdict("gate", &f.v2).as_deref(), Some("pending"));
            "waiting"
        } else {
            "queued"
        };
        let waiting_before = f.lab.count("waiting", Some(&f.change));

        f.set_attrs("f.txt merge=take-main\n");
        f.read_main_after_rule_switch(expected_before);
        assert_eq!(
            f.verdict_count(&f.cand_v2),
            1,
            "{tag}: ordinary main read must leave candidate verdict intact"
        );

        let reply = f.vote("gate", &f.v2, decision.clone());
        assert_eq!(reply["used"], false, "{tag}: {reply}");
        assert_eq!(reply["commit"], f.v2, "{tag}: {reply}");
        assert_eq!(reply["decision"], decision, "{tag}: {reply}");

        f.assert_ended_noop_and_kept_peers();
        assert_eq!(
            f.verdict("gate", &f.v2).as_deref(),
            decision.as_str(),
            "{tag}: version commit remains a valid verdict target"
        );
        assert_eq!(
            f.lab.count("waiting", Some(&f.change)),
            waiting_before,
            "{tag}: noop entry must not emit a waiting event"
        );

        // Contrast: a late vote on the discarded candidate commit is unused and not stored.
        let late_cand = f.vote("gate", &f.cand_v2, json!("pass"));
        assert_eq!(late_cand["used"], false, "{tag}: {late_cand}");
        assert_eq!(f.verdict_count(&f.cand_v2), 0, "{tag}");

        // Switch back to `keep-ours` and re-enqueue: old `noop` history stays immutable while
        // the persisted version verdict takes effect on the new entry.
        f.set_attrs("f.txt merge=keep-ours\n");
        assert_eq!(f.ask(json!({"op": "main"}))["merge_rules"], f.fp_initial);
        let retried = f.ask(json!({"op": "enqueue", "change": f.change, "version": f.v2}));
        assert_ne!(retried["entry"], f.entry_id, "{tag}: {retried}");
        let old_hist = f.lab.entry(f.entry_id);
        assert_eq!(old_hist["state"], "noop", "{tag}: {old_hist}");
        assert_eq!(old_hist["reason"], "empty", "{tag}: {old_hist}");
        assert_eq!(old_hist["attempts"], 1, "{tag}: {old_hist}");
        match tag {
            "pass" => {
                assert_eq!(retried["state"], "landed", "{retried}");
                assert_eq!(f.lab.main_line("f.txt", 2), "next-v2");
            }
            "fail" => {
                assert_eq!(retried["state"], "rejected", "{retried}");
                assert_eq!(retried["reason"], "hook", "{retried}");
                assert_eq!(f.lab.main(), f.main_before);
            }
            "pending" => {
                assert_eq!(retried["state"], "waiting", "{retried}");
                assert_eq!(f.lab.main(), f.main_before);
            }
            "null" => {
                assert_eq!(retried["state"], "queued", "{retried}");
                assert_eq!(f.lab.main(), f.main_before);
            }
            _ => unreachable!(),
        }
    }
}

// 直接改 git config 里的自定义合并驱动命令（不改 .git/info/attributes），并传版本提交的短前缀：
// 同样在普通 `op: "main"` 读之后由版本 verdict 触发重判为 noop 且 used=false。
#[test]
fn in_place_driver_config_change_to_noop_rechecks_on_short_version_verdict() {
    let f = DriverFixture::new("ver-noop-cfg");
    f.lab.git(
        &f.lab.repo(),
        &["config", "merge.keep-ours.driver", "cat %B > %A"],
    );
    f.read_main_after_rule_switch("queued");

    let short_ver = &f.v2[..12];
    let reply = f.vote("gate", short_ver, json!("pass"));
    assert_eq!(reply["used"], false, "{reply}");
    assert_eq!(reply["commit"], f.v2, "{reply}");
    f.assert_ended_noop_and_kept_peers();
    assert_eq!(f.verdict("gate", &f.v2).as_deref(), Some("pass"));
}

// 对照 1（未换规则 + 提交号与版本号区分 + 同改动其他版本）：
// 规则不变时，传版本号 "2" 与传未排队的旧版本 v1 均 used=false 且保留候选；
// 传排队版本提交 v2 则 used=true，先 pending 保持同一候选，再 pass 直接落该候选。
#[test]
fn unchanged_rule_distinguishes_version_seq_other_version_and_queued_commit() {
    let f = DriverFixture::new("ver-noop-ctrl-same");
    let m = f.ask(json!({"op": "main"}));
    assert_eq!(m["merge_rules"], f.fp_initial);
    assert_eq!(m["wanted"], 2);

    // Version sequence number ("2") is not a commit SHA.
    let by_seq = f.vote("gate", &f.v2_seq.to_string(), json!("pass"));
    assert_eq!(by_seq["used"], false, "{by_seq}");
    assert_eq!(by_seq["commit"], f.v2_seq.to_string(), "{by_seq}");
    assert_eq!(f.verdict("gate", &f.v2_seq.to_string()), None);
    assert_eq!(f.verdict("gate", &f.v2), None);

    // Earlier published version commit v1 (seq=1) is not the queued version v2 (seq=2).
    let by_v1 = f.vote("gate", &f.v1, json!("pass"));
    assert_eq!(by_v1["used"], false, "{by_v1}");
    assert_eq!(by_v1["commit"], f.v1, "{by_v1}");
    assert_eq!(f.verdict("gate", &f.v1).as_deref(), Some("pass"));
    assert_eq!(f.verdict("gate", &f.v2), None);

    let still = f.passive_queue(&f.change);
    assert_eq!(still["entry"], f.entry_id, "{still}");
    assert_eq!(still["state"], "queued", "{still}");
    assert_eq!(still["candidate"], f.cand_v2, "{still}");
    assert_eq!(still["attempts"], 1, "{still}");
    assert_eq!(f.cand_ref(f.entry_id).as_deref(), Some(f.cand_v2.as_str()));
    assert_eq!(f.lab.main(), f.main_before);

    // Queued version commit v2 under unchanged rules: pending then pass lands the exact candidate.
    let pend = f.vote("gate", &f.v2, json!("pending"));
    assert_eq!(pend["used"], true, "{pend}");
    let waiting = f.passive_queue(&f.change);
    assert_eq!(waiting["state"], "waiting", "{waiting}");
    assert_eq!(waiting["candidate"], f.cand_v2, "{waiting}");
    assert_eq!(waiting["attempts"], 1, "{waiting}");

    let pass = f.vote("gate", &f.v2, json!("pass"));
    assert_eq!(pass["used"], true, "{pass}");
    let landed = f.passive_queue(&f.change);
    assert_eq!(landed["state"], "landed", "{landed}");
    assert_eq!(landed["candidate"], f.cand_v2, "{landed}");
    assert_eq!(landed["attempts"], 1, "{landed}");
    assert_eq!(f.lab.main(), f.cand_v2);
    assert_eq!(f.lab.main_line("f.txt", 2), "next-v2");
    assert_eq!(f.lab.entry(f.first_entry)["state"], "landed");
}

// 对照 2（其他在排版本）：
// f.txt 切到 take-main 并经普通 `op: "main"` 读之后，给改 g.txt 的在排版本 peer_ver 发 verdict：
// peer_ver 仍有效（used=true）、保持原候选并可正常落地，而受影响条目在随后的 pass 里结清为 noop。
#[test]
fn unaffected_other_queued_version_stays_used_and_lands_exact_candidate() {
    let f = DriverFixture::new("ver-noop-ctrl-peer");
    f.set_attrs("f.txt merge=take-main\n");
    f.read_main_after_rule_switch("queued");

    let peer_pend = f.vote("gate", &f.peer_ver, json!("pending"));
    assert_eq!(peer_pend["used"], true, "{peer_pend}");
    assert_eq!(peer_pend["commit"], f.peer_ver, "{peer_pend}");
    assert_eq!(f.lab.count("waiting", Some(&f.peer_change)), 1);
    assert_eq!(f.lab.count("waiting", Some(&f.change)), 0);

    let peer_w = f.passive_queue(&f.peer_change);
    assert_eq!(peer_w["entry"], f.peer_entry_id, "{peer_w}");
    assert_eq!(peer_w["state"], "waiting", "{peer_w}");
    assert_eq!(peer_w["candidate"], f.cand_peer, "{peer_w}");
    assert_eq!(peer_w["attempts"], 1, "{peer_w}");
    assert_eq!(
        f.cand_ref(f.peer_entry_id).as_deref(),
        Some(f.cand_peer.as_str())
    );

    let noop_e = f.passive_queue(&f.change);
    assert_eq!(noop_e["entry"], f.entry_id, "{noop_e}");
    assert_eq!(noop_e["state"], "noop", "{noop_e}");
    assert_eq!(noop_e["reason"], "empty", "{noop_e}");
    assert_eq!(noop_e["attempts"], 1, "{noop_e}");
    assert_eq!(f.cand_ref(f.entry_id), None);

    let peer_pass = f.vote("gate", &f.peer_ver, json!("pass"));
    assert_eq!(peer_pass["used"], true, "{peer_pass}");
    let peer_landed = f.passive_queue(&f.peer_change);
    assert_eq!(peer_landed["state"], "landed", "{peer_landed}");
    assert_eq!(peer_landed["candidate"], f.cand_peer, "{peer_landed}");
    assert_eq!(peer_landed["attempts"], 1, "{peer_landed}");
    assert_eq!(f.lab.main(), f.cand_peer);
    assert_eq!(f.lab.on_main("g.txt"), "from-peer");
    assert_eq!(f.lab.main_line("f.txt", 2), "from-first");
    assert_eq!(f.lab.entry(f.entry_id)["state"], "noop");
    assert_eq!(f.lab.entry(f.first_entry)["state"], "landed");
}
