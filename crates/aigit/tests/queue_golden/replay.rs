//! Driving the real `aigit` program through one `QueueV3` model trace.
use crate::common::{Lab, MAIN, Run};
use crate::model::{MergeRule, Obs, Scenario};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::process::{Command, Stdio};

pub type CandSnapshot = BTreeMap<i64, (Option<String>, Option<String>)>;

pub struct Replay {
    pub lab: Lab,
    pub db: rusqlite::Connection,
    pub sym_to_sha: HashMap<String, String>,
    pub sha_to_sym: HashMap<String, String>,
    pub rules: Vec<MergeRule>,
    pub init_tree: BTreeMap<String, i64>,
    pub pre_init_tree: BTreeMap<String, i64>,
    pub pre_init_sha: Option<String>,
    pub init_sha: String,
    /// Last step's `aigit request` output, checked by `observe`.
    pub last_run: Option<Run>,
    /// Candidate `(candidate, main_at)` before the current step ran.
    pub before_cands: CandSnapshot,
    /// Active entries' candidate SHAs before the current step (for verdict-cleanup checks).
    pub tracked_cands: Vec<String>,
}

impl Replay {
    pub fn new(sc: &Scenario) -> Replay {
        let lab = Lab::new(&format!("q3-{}-{}", sc.seed, sc.name));
        lab.no_follow();

        let mut init_tree: BTreeMap<String, i64> = BTreeMap::new();
        let mut need_pre_init = false;
        for r in &sc.merge_rules {
            if r.outcome == "conflict" && r.kind == "land" {
                let ch = r.change.expect("land conflict rule needs change");
                let val = if r.main.is_none() {
                    need_pre_init = true;
                    1
                } else {
                    0
                };
                init_tree.insert(format!("conflict_{ch}.txt"), val);
            }
        }
        let mut pre_init_tree = init_tree.clone();
        if need_pre_init {
            for r in &sc.merge_rules {
                if r.outcome == "conflict" && r.kind == "land" && r.main.is_none() {
                    let ch = r.change.unwrap();
                    pre_init_tree.insert(format!("conflict_{ch}.txt"), 0);
                }
            }
        }

        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let mut r = Replay {
            lab,
            db,
            sym_to_sha: HashMap::new(),
            sha_to_sym: HashMap::new(),
            rules: Vec::new(),
            init_tree,
            pre_init_tree,
            pre_init_sha: None,
            init_sha: String::new(),
            last_run: None,
            before_cands: BTreeMap::new(),
            tracked_cands: Vec::new(),
        };
        for mr in &sc.merge_rules {
            r.rules.push(MergeRule {
                main: mr.main.clone(),
                kind: mr.kind.clone(),
                change: mr.change,
                version: mr.version,
                outcome: mr.outcome.clone(),
            });
        }
        r.init_repo_commits(need_pre_init);
        r.set_checks(&sc.required);
        r.prepublish_versions(sc);
        r
    }

    pub fn change_id(ch: usize) -> String {
        format!("{ch:016x}")
    }

    pub fn parse_change_id(id: &str) -> usize {
        usize::from_str_radix(id, 16).unwrap_or_else(|e| panic!("bad change id {id}: {e}"))
    }

    pub fn git_stdin(&self, args: &[&str], stdin: &str) -> String {
        let mut child = Command::new("git")
            .current_dir(self.lab.repo())
            .env("HOME", &self.lab.root)
            .env("GIT_CONFIG_GLOBAL", self.lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn make_tree(&self, files: &BTreeMap<String, i64>) -> String {
        let mut entries = Vec::with_capacity(files.len() + 1);
        let base_blob = self.git_stdin(&["hash-object", "-w", "--stdin"], "base\n");
        entries.push(format!("100644 blob {base_blob}\tbase.txt"));
        for (name, val) in files {
            let blob = self.git_stdin(&["hash-object", "-w", "--stdin"], &format!("{val}\n"));
            entries.push(format!("100644 blob {blob}\t{name}"));
        }
        entries.sort();
        self.git_stdin(&["mktree"], &(entries.join("\n") + "\n"))
    }

    fn commit_tree(&self, tree: &str, parent: &str, msg: &str) -> String {
        self.git_stdin(&["commit-tree", tree, "-p", parent], msg)
    }

    fn init_repo_commits(&mut self, need_pre_init: bool) {
        let repo = self.lab.repo();
        let seed_parent = self.lab.main();
        let init_parent = if need_pre_init {
            let pre_tree = self.make_tree(&self.pre_init_tree);
            let pre = self.commit_tree(&pre_tree, &seed_parent, "pre_init\n");
            self.pre_init_sha = Some(pre.clone());
            pre
        } else {
            seed_parent
        };
        let tree = self.make_tree(&self.init_tree);
        let init = self.commit_tree(&tree, &init_parent, "init\n");
        self.lab.git(&repo, &["update-ref", MAIN, &init]);
        self.lab
            .git(&repo, &["update-ref", "refs/heads/main", &init]);
        let res = self.lab.request(json!({"op": "main"}));
        assert_eq!(res.code, 0, "init reconcile failed: {}", res.out);
        self.init_sha = init.clone();
        self.record_sym("init", &init);
    }

    pub fn record_sym(&mut self, sym: &str, sha: &str) {
        if let Some(prev) = self.sym_to_sha.get(sym) {
            assert_eq!(
                prev, sha,
                "symbolic commit {sym} mapped to different SHAs: {prev} vs {sha}"
            );
            return;
        }
        self.sym_to_sha.insert(sym.to_string(), sha.to_string());
        self.sha_to_sym.insert(sha.to_string(), sym.to_string());
    }

    pub fn resolve_sym(&self, sym: &str) -> String {
        if let Some(sha) = self.sym_to_sha.get(sym) {
            return sha.clone();
        }
        if let Some(rest) = sym.strip_prefix("bogus:") {
            let n: u64 = rest.parse().unwrap_or(1);
            return format!("{:040x}", 0xdead_0000_0000u64 + n);
        }
        panic!("unknown symbolic commit in trace: {sym}");
    }

    pub fn set_checks(&self, required: &[String]) {
        let repo = self.lab.repo();
        let _ = self
            .lab
            .git_code(&repo, &["config", "--unset-all", "aigit.preLand"]);
        for name in required {
            self.lab
                .git(&repo, &["config", "--add", "aigit.preLand", name]);
        }
    }

    /// Pre-publish every `(change, 1..=max_ver)` referenced in the trace so
    /// `versions.seq` matches numeric version order and `verdict`/`close` work.
    fn prepublish_versions(&mut self, sc: &Scenario) {
        let mut max_ver: BTreeMap<usize, usize> = BTreeMap::new();
        let mut note = |ch: usize, v: usize| {
            let e = max_ver.entry(ch).or_insert(0);
            if v > *e {
                *e = v;
            }
        };
        for r in &sc.merge_rules {
            if let (Some(ch), Some(v)) = (r.change, r.version) {
                note(ch, v);
            }
        }
        for st in &sc.steps {
            if let (Some(ch), Some(v)) = (
                st.get("change").and_then(Value::as_u64),
                st.get("version").and_then(Value::as_u64),
            ) {
                note(ch as usize, v as usize);
            }
            if let Some(ch) = st.get("change").and_then(Value::as_u64) {
                note(ch as usize, 1);
            }
            if let Some(v) = st.pointer("/expect/version").and_then(Value::as_u64) {
                for ch in 1..=4 {
                    note(ch, v as usize);
                }
            }
            if let Some(c) = st.get("commit").and_then(Value::as_str)
                && let Some(rest) = c.strip_prefix("v:")
                && let Some((ch, v)) = rest.split_once(':')
            {
                note(ch.parse().unwrap(), v.parse().unwrap());
            }
        }
        for (ch, hi) in max_ver {
            for v in 1..=hi {
                self.publish_version(ch, v);
            }
        }
    }

    fn publish_version(&mut self, ch: usize, ver: usize) {
        let mut parent = self.init_sha.clone();
        let mut files = self.init_tree.clone();
        let mut matched = false;
        for r in &self.rules {
            if r.kind == "land" && r.change == Some(ch) && r.version == Some(ver) {
                matched = true;
                match (r.outcome.as_str(), r.main.as_deref()) {
                    ("conflict", None) => {
                        parent = self.pre_init_sha.clone().expect("pre_init missing");
                        files = self.pre_init_tree.clone();
                        files.insert(format!("c_{ch}.txt"), ver as i64);
                        files.insert(format!("conflict_{ch}.txt"), 2);
                    }
                    ("conflict", Some(_)) => {
                        files.insert(format!("c_{ch}.txt"), ver as i64);
                        files.insert(format!("conflict_{ch}.txt"), 2);
                    }
                    ("noop", _) => {}
                    _ => {
                        files.insert(format!("c_{ch}.txt"), ver as i64);
                    }
                }
                break;
            }
        }
        if !matched {
            files.insert(format!("c_{ch}.txt"), ver as i64);
        }
        let tree = self.make_tree(&files);
        let change = Self::change_id(ch);
        let msg = format!("c{ch} v{ver}\n\nAigit-Change: {change}\n");
        let sha = self.commit_tree(&tree, &parent, &msg);
        let res = self.lab.request(json!({
            "op": "publish",
            "change": change,
            "commit": sha,
            "title": format!("c{ch}"),
        }));
        assert_eq!(res.code, 0, "prepublish c{ch} v{ver}: {}", res.out);
        self.record_sym(&format!("v:{ch}:{ver}"), &sha);
    }

    fn make_ext_commit(&self, ext_id: u64, base_sha: &str) -> String {
        let repo = self.lab.repo();
        let listing = self.lab.git(&repo, &["ls-tree", base_sha]);
        let ext_sym = format!("ext:{ext_id}");
        let mut overrides: BTreeMap<String, i64> = BTreeMap::new();
        overrides.insert(format!("ext_{ext_id}.txt"), ext_id as i64);
        for r in &self.rules {
            if r.outcome == "conflict" && r.kind == "land" && r.main.as_deref() == Some(&ext_sym) {
                let ch = r.change.unwrap();
                overrides.insert(format!("conflict_{ch}.txt"), 1);
            }
        }
        let mut lines: Vec<String> = listing
            .lines()
            .filter(|line| {
                let name = line.split('\t').nth(1).unwrap_or("");
                !overrides.contains_key(name)
            })
            .map(str::to_string)
            .collect();
        for (name, val) in &overrides {
            let blob = self.git_stdin(&["hash-object", "-w", "--stdin"], &format!("{val}\n"));
            lines.push(format!("100644 blob {blob}\t{name}"));
        }
        lines.sort();
        let tree = self.git_stdin(&["mktree"], &(lines.join("\n") + "\n"));
        self.commit_tree(&tree, base_sha, &format!("ext {ext_id}\n"))
    }

    fn send_req(&self, mut req: Value, crash: Option<&str>) -> Run {
        if let Some(map) = req.as_object_mut() {
            map.entry("protocol").or_insert_with(|| Value::from(2));
        }
        let mut envs: Vec<(&str, &str)> = vec![("AIGIT_NO_RUNNER", "1")];
        if let Some(fp) = crash {
            envs.push(("AIGIT_FAILPOINT", fp));
        }
        self.lab.run(
            &self.lab.repo(),
            &["request"],
            &envs,
            Some(&req.to_string()),
        )
    }

    pub fn snapshot_active(&self) -> CandSnapshot {
        let sql = "SELECT id, candidate, main_at FROM queue WHERE outcome IS NULL ORDER BY id";
        let mut stmt = self.db.prepare(sql).unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    pub fn exec_step(&mut self, st: &Value, obs: &Obs, ctx: &str) {
        self.before_cands = self.snapshot_active();
        let op = st["op"].as_str().unwrap();
        let crash = st.get("crash").and_then(Value::as_str);
        self.last_run = match op {
            "enqueue" => Some(self.step_enqueue(st, crash, ctx)),
            "cancel" => Some(self.step_cancel(st, crash)),
            "close" => Some(self.step_close(st, crash)),
            "verdict" => Some(self.step_verdict(st, crash)),
            "advance" => Some(self.step_advance(st, crash)),
            "set_checks" => {
                let reqs: Vec<String> = st["required"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_str().unwrap().to_string())
                    .collect();
                self.set_checks(&reqs);
                None
            }
            "reconcile" => Some(self.send_req(json!({"op": "main"}), crash)),
            other => panic!("{ctx}: unknown op {other}"),
        };
        self.capture_new_candidates(obs);
    }

    fn step_enqueue(&self, st: &Value, crash: Option<&str>, ctx: &str) -> Run {
        let req = if let Some(ch) = st.get("change").and_then(Value::as_u64) {
            let ver = st["version"].as_u64().unwrap() as usize;
            let sha = self.resolve_sym(&format!("v:{ch}:{ver}"));
            json!({
                "op": "enqueue",
                "change": Self::change_id(ch as usize),
                "version": sha,
                "message": format!("c{ch} v{ver}"),
            })
        } else if let Some(rev) = st.get("revert").and_then(Value::as_str) {
            json!({"op": "enqueue", "revert": self.resolve_sym(rev), "message": "revert"})
        } else if let Some(to) = st.get("to").and_then(Value::as_str) {
            let exp_main = st["expect"]["main"].as_str().unwrap();
            json!({
                "op": "enqueue",
                "to": self.resolve_sym(to),
                "expect": {"main": self.resolve_sym(exp_main)},
                "message": "rollback",
            })
        } else {
            panic!("{ctx}: unrecognized enqueue {st}");
        };
        self.send_req(req, crash)
    }

    fn step_cancel(&self, st: &Value, crash: Option<&str>) -> Run {
        let entry = st["entry"].as_i64().unwrap();
        let mut req = json!({"op": "cancel", "entry": entry});
        if let Some(exp_ver) = st.pointer("/expect/version").and_then(Value::as_u64) {
            let ch: Option<String> = self
                .db
                .query_row("SELECT change_id FROM queue WHERE id=?1", [entry], |r| {
                    r.get(0)
                })
                .ok();
            let ver_sha = match ch.filter(|c| !c.is_empty()) {
                Some(cid) => {
                    let cnum = Self::parse_change_id(&cid);
                    self.resolve_sym(&format!("v:{cnum}:{exp_ver}"))
                }
                None => self.resolve_sym(&format!("bogus:{exp_ver}")),
            };
            req["expect"] = json!({"version": ver_sha});
        }
        self.send_req(req, crash)
    }

    fn step_close(&self, st: &Value, crash: Option<&str>) -> Run {
        let ch = st["change"].as_u64().unwrap() as usize;
        self.send_req(
            json!({"op": "close", "change": Self::change_id(ch), "reason": "done"}),
            crash,
        )
    }

    fn step_verdict(&self, st: &Value, crash: Option<&str>) -> Run {
        let by = st["by"].as_str().unwrap();
        let commit = self.resolve_sym(st["commit"].as_str().unwrap());
        let decision = st.get("decision").cloned().unwrap_or(Value::Null);
        let msg = match decision.as_str() {
            Some("fail") => format!("{by} fail"),
            Some("pending") => format!("{by} pending"),
            _ => String::new(),
        };
        self.send_req(
            json!({
                "op": "verdict",
                "by": by,
                "commit": commit,
                "decision": decision,
                "message": msg,
            }),
            crash,
        )
    }

    fn step_advance(&mut self, st: &Value, crash: Option<&str>) -> Run {
        let ext_id = st["ext_id"].as_u64().unwrap();
        let sym = format!("ext:{ext_id}");
        let sha = match self.sym_to_sha.get(&sym) {
            Some(existing) => existing.clone(),
            None => self.make_ext_commit(ext_id, &self.lab.main()),
        };
        let mut req = json!({"op": "advance", "commit": sha});
        if let Some(exp_main) = st.pointer("/expect/main").and_then(Value::as_str) {
            req["expect"] = json!({"main": self.resolve_sym(exp_main)});
        }
        let run = self.send_req(req, crash);
        if run.code == 0 || run.code == 86 {
            self.record_sym(&sym, &sha);
        }
        run
    }

    /// Capture newly created candidate SHAs from SQLite rows and `refs/aigit/main`.
    fn capture_new_candidates(&mut self, obs: &Obs) {
        let mut pairs: Vec<(String, String)> = Vec::new();
        for e in &obs.queue {
            if let Some(sym) = &e.candidate {
                let sha: Option<String> = self
                    .db
                    .query_row("SELECT candidate FROM queue WHERE id=?1", [e.entry], |r| {
                        r.get(0)
                    })
                    .unwrap();
                if let Some(sha) = sha {
                    pairs.push((sym.clone(), sha));
                }
            }
        }
        for e in &obs.ended {
            if let Some(sym) = &e.candidate {
                let sha: Option<String> = self
                    .db
                    .query_row("SELECT candidate FROM queue WHERE id=?1", [e.entry], |r| {
                        r.get(0)
                    })
                    .unwrap();
                if let Some(sha) = sha {
                    pairs.push((sym.clone(), sha));
                }
            }
        }
        for (sym, sha) in pairs {
            self.record_sym(&sym, &sha);
            if !self.tracked_cands.contains(&sha) {
                self.tracked_cands.push(sha);
            }
        }
    }
}
