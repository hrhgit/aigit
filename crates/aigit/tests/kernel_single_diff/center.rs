use crate::common::{Lab, MAIN};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, io::Write, path::PathBuf, process::Stdio};

pub(super) const CHANGE: &str = "aa001122";
pub(super) struct Center {
    pub lab: Lab,
    pub bin: PathBuf,
    pub base: String,
    pub versions: Vec<String>,
    pub last_land: Option<String>,
    aliases: Vec<(String, String)>,
}

impl Center {
    pub fn new(bin: PathBuf) -> Self {
        let mut lab = Lab::empty("single-diff");
        for key in ["GIT_AUTHOR_DATE", "GIT_COMMITTER_DATE"] {
            lab.env.push((key.into(), "1700000000 +0000".into()));
        }
        lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
        let repo = lab.repo();
        fs::create_dir(&repo).unwrap();
        lab.git(&repo, &["init", "-q", "-b", "main"]);
        lab.git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
        let init = lab
            .command(bin.to_str().unwrap(), &repo)
            .arg("init")
            .output()
            .unwrap();
        assert!(init.status.success(), "{init:?}");
        let db = Connection::open(lab.data().join("state.db")).unwrap();
        db.execute("UPDATE meta SET value='12345678' WHERE key='machine'", [])
            .unwrap();
        let base = lab.git(&repo, &["rev-parse", MAIN]);
        let versions = (0..3)
            .map(|i| {
                fs::write(repo.join("feature"), format!("version {i}\n")).unwrap();
                lab.git(&repo, &["add", "feature"]);
                let tree = lab.git(&repo, &["write-tree"]);
                lab.git(
                    &repo,
                    &[
                        "commit-tree",
                        &tree,
                        "-p",
                        &base,
                        "-m",
                        &format!("v{i}\n\nAigit-Change: {CHANGE}"),
                    ],
                )
            })
            .collect();
        Self {
            lab,
            bin,
            base,
            versions,
            last_land: None,
            aliases: vec![],
        }
    }
    pub fn git(&self, args: &[&str]) -> String {
        self.lab.git(&self.lab.repo(), args)
    }
    pub fn request(&self, mut body: Value) -> Value {
        body["protocol"] = json!(2);
        let mut proc = self
            .lab
            .command(self.bin.to_str().unwrap(), &self.lab.repo())
            .arg("request")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        proc.stdin
            .take()
            .unwrap()
            .write_all(body.to_string().as_bytes())
            .unwrap();
        let out = proc.wait_with_output().unwrap();
        let reply: Value =
            serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{body}: {e}: {out:?}"));
        json!([out.status.code(), reply])
    }
    pub fn raw_commit(&self, parent: &str, message: &str) -> String {
        let tree = self.git(&["rev-parse", &format!("{parent}^{{tree}}")]);
        self.git(&["commit-tree", &tree, "-p", parent, "-m", message])
    }
    pub fn observed(&self) -> [Value; 2] {
        [
            self.request(json!({"op":"events", "since":0})),
            self.request(json!({"op":"changes", "all":true, "with":["landings","versions"]})),
        ]
    }
    pub fn remember(&mut self, sha: &str, step: usize) {
        if !self.aliases.iter().any(|(id, _)| id == sha) {
            self.aliases.push((sha.into(), format!("main-{step}")));
        }
    }
    pub fn canonical(&self, mut value: Value) -> Value {
        self.normalize(&mut value);
        value
    }
    fn normalize(&self, value: &mut Value) {
        match value {
            Value::Array(arr) => {
                for v in arr {
                    self.normalize(v)
                }
            }
            Value::Object(obj) => {
                // AdditiveLive: the extra boolean is checked against the existing revert SHA.
                if obj.contains_key("main_commit")
                    && let Some(live) = obj.remove("live")
                {
                    assert_eq!(live, obj["reverted"].is_null());
                }
                for (key, v) in obj.iter_mut() {
                    if matches!(
                        key.as_str(),
                        "time" | "since" | "created" | "enqueued" | "ended" | "closed" | "updated"
                    ) && v.is_number()
                    {
                        *v = json!("timestamp");
                    } else {
                        self.normalize(v);
                    }
                }
            }
            Value::String(s) => {
                for (sha, label) in &self.aliases {
                    *s = s.replace(sha, label).replace(&sha[..12], label);
                }
            }
            _ => {}
        }
    }
}
