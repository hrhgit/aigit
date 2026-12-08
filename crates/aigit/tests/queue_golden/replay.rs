//! Driving the kernel through one model trace: what the outside does at a
//! step goes through the commands a program uses (`aigit request`, `aigit
//! queue cancel|retry`), the hook answers as the trace says, one runner asks
//! about one request.
use crate::common::{Lab, MAIN};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

const GOLDEN_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../formal/queue-v2-golden.jsonl"
);
/// One tick of the model, in seconds on the kernel's clock.
pub const TICK_SECS: i64 = 1000;
const HALF_TICK: i64 = 500;

#[derive(Debug, Deserialize)]
pub struct Scenario {
    pub seed: u64,
    pub name: String,
    pub cfg: Cfg,
    pub init: usize,
    pub steps: Vec<StepAct>,
    pub obs: Vec<Obs>,
}

#[derive(Debug, Deserialize)]
pub struct Cfg {
    #[serde(rename = "R")]
    pub r: i64,
    #[serde(rename = "T")]
    pub t: i64,
    #[serde(rename = "MAX")]
    pub max: i64,
    pub reask: bool,
}

#[derive(Debug, Deserialize)]
pub struct StepAct {
    pub cancels: Vec<usize>,
    pub retries: Vec<usize>,
    pub replaces: Vec<usize>,
    pub arrivals: usize,
    pub ans: String,
    pub moved: bool,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct ActiveObs {
    pub id: usize,
    pub state: String,
    pub attempts: i64,
    pub alarmed: bool,
    pub p: usize,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Obs {
    pub q: Vec<ActiveObs>,
    pub landed: Vec<usize>,
    pub rejected_hook: Vec<usize>,
    pub rejected_moved: Vec<usize>,
    pub dropped: Vec<usize>,
    pub canceled: Vec<usize>,
    pub done_attempts: Vec<(usize, i64)>,
    pub alarmed: Vec<usize>,
    pub reasked: Vec<usize>,
    pub waited: Vec<usize>,
}

impl Cfg {
    pub fn reask_secs(&self) -> i64 {
        match self.reask {
            true => (self.r + 1) * TICK_SECS - HALF_TICK,
            false => 0,
        }
    }

    pub fn alarm_secs(&self) -> i64 {
        match self.t > 0 {
            true => self.t * TICK_SECS - HALF_TICK,
            false => 0,
        }
    }
}

pub fn load_scenarios() -> Vec<Scenario> {
    let text =
        fs::read_to_string(GOLDEN_PATH).unwrap_or_else(|e| panic!("read {GOLDEN_PATH}: {e}"));
    let out: Vec<Scenario> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .enumerate()
        .map(|(i, l)| serde_json::from_str(l).unwrap_or_else(|e| panic!("line {}: {e}", i + 1)))
        .collect();
    assert!(!out.is_empty(), "{GOLDEN_PATH} is empty");
    out
}

pub struct Replay {
    pub lab: Lab,
    pub cfg_reask: i64,
    pub cfg_alarm: i64,
    init_main: String,
    base_tree: String,
    next_id: usize,
    pub to_entry: BTreeMap<usize, i64>,
    pub to_model: BTreeMap<i64, usize>,
    revs: BTreeMap<usize, usize>,
    /// Every version published for a model id, oldest first.
    pub versions: BTreeMap<usize, Vec<String>>,
    pub db: rusqlite::Connection,
    /// The last event already checked.
    pub seen_seq: i64,
}

impl Replay {
    pub fn new(sc: &Scenario, tag: &str) -> Replay {
        assert_eq!(sc.cfg.max, 20, "kernel MAX_ATTEMPTS is 20 ({})", sc.name);
        let lab = Lab::new(&format!("golden-{tag}-{}", sc.seed));
        lab.no_follow();
        let repo = lab.repo();
        let (cfg_reask, cfg_alarm) = (sc.cfg.reask_secs(), sc.cfg.alarm_secs());
        lab.git(
            &repo,
            &["config", "aigit.reaskAfter", &cfg_reask.to_string()],
        );
        lab.git(
            &repo,
            &["config", "aigit.queueAlarm", &cfg_alarm.to_string()],
        );
        lab.hook(
            r#"cat > /dev/null
read -r ans moved tag < "$AIGIT_DIR/hook-plan"
if [ "$moved" = "true" ]; then
  main=$(git rev-parse refs/aigit/main)
  tree=$(git rev-parse "${main}^{tree}")
  commit=$(printf 'outside %s\n' "$tag" | git commit-tree "$tree" -p "$main")
  git update-ref refs/aigit/main "$commit" "$main"
fi
case "$ans" in
  allow) exit 0 ;;
  deny) echo "golden deny" >&2; exit 1 ;;
  pending) printf '{"decision":"pending","reason":"golden wait"}\n'; exit 0 ;;
  *) echo "the hook is not asked on: $ans" >&2; exit 2 ;;
esac"#,
        );
        let init_main = lab.main();
        let base_tree = lab.git(&repo, &["ls-tree", &init_main]);
        let db = rusqlite::Connection::open(lab.data().join("state.db")).unwrap();
        let mut r = Replay {
            lab,
            cfg_reask,
            cfg_alarm,
            init_main,
            base_tree,
            next_id: 1,
            to_entry: BTreeMap::new(),
            to_model: BTreeMap::new(),
            revs: BTreeMap::new(),
            versions: BTreeMap::new(),
            db,
            seen_seq: 0,
        };
        for _ in 0..sc.init {
            r.arrive();
        }
        r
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
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.as_bytes()).unwrap();
        drop(input);
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "git {args:?}: {said}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn change_id(model_id: usize) -> String {
        format!("{model_id:016x}")
    }

    fn file(model_id: usize) -> String {
        format!("c{model_id:04}.txt")
    }

    fn publish_version(&mut self, model_id: usize) -> String {
        let rev = self.revs.entry(model_id).or_insert(0);
        *rev += 1;
        let rev_num = *rev;
        let change = Self::change_id(model_id);
        let body = format!("c{model_id}-v{rev_num}\n");
        let blob = self.git_stdin(&["hash-object", "-w", "--stdin"], &body);
        let file = Self::file(model_id);
        let tree_input = format!("100644 blob {blob}\t{file}\n{}\n", self.base_tree);
        let tree = self.git_stdin(&["mktree"], &tree_input);
        let commit = self.git_stdin(
            &["commit-tree", &tree, "-p", &self.init_main],
            &format!("c{model_id} v{rev_num}\n\nAigit-Change: {change}\n"),
        );
        let res = self.lab.request(json!({
            "op": "publish", "change": change, "commit": commit,
            "title": format!("c{model_id}")
        }));
        assert_eq!(res.code, 0, "publish c{model_id}: {}", res.out);
        self.versions
            .entry(model_id)
            .or_default()
            .push(commit.clone());
        commit
    }

    pub fn arrive(&mut self) -> usize {
        let model_id = self.next_id;
        self.next_id += 1;
        let commit = self.publish_version(model_id);
        let rid = format!("arrive-{model_id}");
        let res = self.lab.request(json!({
            "op": "enqueue", "change": Self::change_id(model_id),
            "version": commit, "message": format!("c{model_id}"), "request_id": rid
        }));
        assert_eq!(res.code, 0, "enqueue c{model_id}: {}", res.out);
        assert_eq!(res.json["request_id"], rid, "{}", res.out);
        let entry_id = res.json["entry"].as_i64().unwrap();
        self.to_entry.insert(model_id, entry_id);
        self.to_model.insert(entry_id, model_id);
        model_id
    }

    fn replace(&mut self, model_id: usize, ctx: &str) {
        let entry_id = self.to_entry[&model_id];
        let before = self
            .lab
            .request(json!({"op": "entry", "entry": entry_id}))
            .json;
        let commit = self.publish_version(model_id);
        let rid = format!("replace-{model_id}-{}", self.revs[&model_id]);
        let res = self.lab.request(json!({
            "op": "enqueue", "change": Self::change_id(model_id), "request_id": rid,
            "version": commit, "message": format!("c{model_id} replace")
        }));
        assert_eq!(res.code, 0, "{ctx}: replace c{model_id}: {}", res.out);
        let after = &res.json;
        assert_eq!(after["entry"], entry_id, "{ctx}: replace changed entry id");
        assert_eq!(after["state"], "queued", "{ctx}: replace did not requeue");
        assert_eq!(after["attempts"], before["attempts"], "{ctx}: attempts");
        assert_eq!(after["enqueued"], before["enqueued"], "{ctx}: enqueued");
        assert_eq!(after["version"], commit.as_str(), "{ctx}: version");
        assert_eq!(after["request_id"], rid, "{ctx}: request_id");
    }

    fn state_of(&self, model_id: usize) -> String {
        let sql = "SELECT state FROM queue WHERE id=?1";
        let id = self.to_entry[&model_id];
        self.db.query_row(sql, [id], |r| r.get(0)).unwrap()
    }

    pub fn apply_external(&mut self, act: &StepAct, ctx: &str) {
        let repo = self.lab.repo();
        for &id in &act.cancels {
            let eid = self.to_entry[&id].to_string();
            let res = self.lab.quiet(&repo, &["queue", "cancel", &eid]);
            assert_eq!(res["state"], "canceled", "{ctx}: cancel #{id}: {res}");
        }
        for &id in &act.retries {
            let waited = self.state_of(id) == "waiting";
            let eid = self.to_entry[&id].to_string();
            let res = self.lab.quiet(&repo, &["queue", "retry", &eid]);
            assert_eq!(res["ok"], true, "{ctx}: retry #{id}: {res}");
            assert_eq!(res["retried"], waited, "{ctx}: retry #{id}: {res}");
        }
        for &id in &act.replaces {
            self.replace(id, ctx);
        }
        for _ in 0..act.arrivals {
            self.arrive();
        }
    }

    /// One tick passes: every request in line was queued and last answered
    /// one tick earlier.
    pub fn tick_clock(&self) {
        self.db
            .execute(
                "UPDATE queue SET enqueued = enqueued - ?1, updated = updated - ?1
                 WHERE state IN ('queued', 'asking', 'landing', 'waiting')",
                [TICK_SECS],
            )
            .unwrap();
    }

    /// The request the runner takes up next: the first queued one, a waiting
    /// one due to be asked again counted as queued.
    pub fn next_up(&self) -> Option<usize> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let sql = "SELECT MIN(id) FROM queue WHERE state='queued'
                   OR (?1 > 0 AND state='waiting' AND updated <= ?2)";
        let args = [self.cfg_reask, now - self.cfg_reask];
        let id: Option<i64> = self.db.query_row(sql, args, |r| r.get(0)).unwrap();
        id.map(|id| self.to_model[&id])
    }

    /// The trace says the next request leaves before any hook is asked
    /// (`drop`): main gets a commit that conflicts with it.
    pub fn conflict_next(&self, tag: &str, ctx: &str) {
        let Some(mid) = self.next_up() else {
            return; // nobody to ask: the model asks nobody either
        };
        let repo = self.lab.repo();
        let main = self.lab.main();
        let file = Self::file(mid);
        let blob = self.git_stdin(&["hash-object", "-w", "--stdin"], &format!("{tag}\n"));
        let listing = self.lab.git(&repo, &["ls-tree", &main]);
        let mut lines: Vec<String> = listing
            .lines()
            .filter(|l| !l.ends_with(&format!("\t{file}")))
            .map(str::to_string)
            .collect();
        lines.push(format!("100644 blob {blob}\t{file}"));
        let tree = self.git_stdin(&["mktree"], &(lines.join("\n") + "\n"));
        let commit = self.git_stdin(&["commit-tree", &tree, "-p", &main], "outside drop\n");
        let moved = self
            .lab
            .git_code(&repo, &["update-ref", MAIN, &commit, &main]);
        assert_eq!(moved.0, 0, "{ctx}: {}", moved.1);
    }

    pub fn write_hook_plan(&self, act: &StepAct, tag: &str) {
        let plan = format!("{} {} {tag}\n", act.ans, act.moved);
        fs::write(self.lab.data().join("hook-plan"), plan).unwrap();
    }

    pub fn run_one_step(&self, ctx: &str) {
        let r = self.lab.run(
            &self.lab.repo(),
            &["queue", "run"],
            &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_ONE_STEP", "1")],
            None,
        );
        assert_eq!(r.code, 0, "{ctx}: queue run failed: {} {}", r.out, r.err);
        assert_eq!(r.json["running"], false, "{ctx}: {}", r.out);
        assert!(r.json["processed"].as_i64().unwrap() <= 1, "{ctx}");
    }

    pub fn total_attempts(&self) -> i64 {
        let sql = "SELECT COALESCE(SUM(attempts), 0) FROM queue";
        self.db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    /// Whether a command that ends now has a runner to start for asking.
    pub fn has_due_work(&self) -> bool {
        self.next_up().is_some()
    }

    /// The request `entry` as the kernel has it, read straight from its
    /// database: no command, so nothing done on the way out.
    pub fn row(&self, entry: i64) -> Value {
        let sql = "SELECT state, reason, detail, candidate, main_at, attempts, version, enqueued
                   FROM queue WHERE id=?1";
        self.db
            .query_row(sql, [entry], |r| {
                let detail: String = r.get(2)?;
                Ok(json!({
                    "state": r.get::<_, String>(0)?, "reason": r.get::<_, String>(1)?,
                    "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
                    "candidate": r.get::<_, Option<String>>(3)?,
                    "main_at": r.get::<_, Option<String>>(4)?,
                    "attempts": r.get::<_, i64>(5)?, "version": r.get::<_, String>(6)?,
                    "enqueued": r.get::<_, i64>(7)?,
                }))
            })
            .unwrap()
    }
}
