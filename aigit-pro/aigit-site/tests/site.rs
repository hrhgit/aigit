use aigit_max_kit::{AgentSession, AgentTurn, MessageState, TurnState};
use aigit_multi_kit::{
    Repo,
    manifest::{self, ChangeEntry, ForgottenManifest, Manifest},
    refs,
};
use aigit_plugin_kit::{git, now};
use aigit_test_kit::http;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

fn site_bin() -> &'static str {
    aigit_test_kit::cargo_bin!("aigit-site")
}
const TIMEOUT: Duration = Duration::from_secs(10);
const SECRET: &str = "private-message-body";

struct Lab {
    _temp: tempfile::TempDir,
    repo: Repo,
    now: i64,
}

impl Lab {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("demo.git");
        assert!(
            Command::new("git")
                .args(["init", "--bare", "-q"])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let repo = Repo::discover(&path, false).unwrap();
        Self {
            _temp: temp,
            repo,
            now: now(),
        }
    }

    fn blob(&self, content: &[u8]) -> String {
        self.repo
            .run_input(&["hash-object", "-w", "--stdin"], Some(content))
            .unwrap()
            .text()
    }

    fn commit(&self, parent: Option<&str>, time: i64, msg: &str, files: &[(&str, &str)]) -> String {
        let entries: String = files
            .iter()
            .map(|(name, body)| format!("100644 blob {}\t{name}\n", self.blob(body.as_bytes())))
            .collect();
        let tree = self
            .repo
            .run_input(&["mktree"], Some(entries.as_bytes()))
            .unwrap()
            .text();
        let mut cmd = self.repo.command();
        cmd.args(["commit-tree", &tree]);
        if let Some(parent) = parent {
            cmd.args(["-p", parent]);
        }
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "test")
                .env(format!("GIT_{role}_EMAIL"), "test@example.invalid")
                .env(format!("GIT_{role}_DATE"), format!("@{time} +0000"));
        }
        git::output(&mut cmd, Some(msg.as_bytes()))
            .unwrap()
            .checked(|| "commit-tree".into())
            .unwrap()
            .text()
    }

    fn sheet(&self, id: &str) -> Manifest {
        Manifest {
            format: aigit_multi_kit::MANIFEST_FORMAT,
            machine: id.into(),
            name: format!("box-{id}"),
            site: format!("box-{id}:/work"),
            written: self.now,
            seq: self.now,
            branch: "main".into(),
            main: self
                .repo
                .read_ref("refs/heads/main")
                .unwrap()
                .unwrap_or_default(),
            synced_shared: None,
            merge_rules: String::new(),
            changes: BTreeMap::new(),
            landed: BTreeMap::new(),
            pins: Default::default(),
            facts: BTreeMap::new(),
            parts: Default::default(),
            drafts_paused: false,
        }
    }

    fn report(&self, id: &str, starts: &[i64]) -> Manifest {
        let mut sheet = self.sheet(id);
        let mut state = MessageState::default();
        state.send(
            id,
            Some("codex/s".into()),
            "other".into(),
            None,
            None,
            SECRET.into(),
        );
        state.update_sessions(id, self.now, |_| {
            vec![AgentSession {
                agent: "codex".into(),
                session: "s".into(),
                title: Some(format!("task-{id}")),
                dir: "/work".into(),
                idle_since: None,
            }]
        });
        state.update_turns(
            id,
            self.now,
            starts
                .iter()
                .map(|start| AgentTurn {
                    agent: "codex".into(),
                    session: "s".into(),
                    start: *start as u64,
                    end: Some((*start + 10) as u64),
                    state: TurnState::Done,
                })
                .collect(),
        );
        sheet.facts.insert(
            "message".into(),
            self.blob(&serde_json::to_vec(&state).unwrap()),
        );
        sheet
    }

    fn push(&self, sheet: &Manifest) {
        let oid = manifest::write_active_commit(&self.repo, sheet, None).unwrap();
        self.repo
            .update_ref(&refs::machine_ref(&sheet.machine), &oid)
            .unwrap();
    }

    fn work(&self) -> Value {
        let result = Command::new(site_bin())
            .arg("work")
            .arg(&self.repo.common_dir)
            .arg("--json")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(!String::from_utf8_lossy(&result.stdout).contains(SECRET));
        serde_json::from_slice(&result.stdout).unwrap()
    }

    fn files(&self) -> BTreeMap<std::path::PathBuf, Vec<u8>> {
        fn visit(dir: &Path, files: &mut BTreeMap<std::path::PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    visit(&path, files);
                } else {
                    files.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        visit(&self.repo.common_dir, &mut files);
        files
    }
}

#[test]
fn two_machines_read_only_and_no_message_bodies() {
    let lab = Lab::new();
    let root = lab.commit(None, lab.now - 20 * 86400, "old", &[]);
    let head = lab.commit(Some(&root), lab.now - 20 * 86400, "old", &[]);
    lab.repo.update_ref("refs/heads/main", &head).unwrap();
    let mut a = lab.report("a", &[lab.now - 200]);
    a.main = root;
    lab.push(&a);
    lab.push(&lab.report("b", &[lab.now - 100]));
    let before = lab.files();
    let refs = lab.repo.list_refs("refs/").unwrap();
    let result = lab.work();
    assert_eq!(lab.files(), before);
    assert_eq!(lab.repo.list_refs("refs/").unwrap(), refs);
    assert_eq!(
        result["repo"],
        lab.repo.common_dir.to_string_lossy().as_ref()
    );
    assert_eq!(result["errors"], json!([]));
    assert_eq!(result["has_overview"], false);
    assert_eq!(result["has_conflicts"], false);
    assert_eq!(result["machines"][0]["behind"], 1);
    assert_eq!(result["machines"][1]["behind"], 0);
    assert_eq!(result["sessions"].as_array().unwrap().len(), 2);
    for (i, id) in ["a", "b"].iter().enumerate() {
        let m = &result["machines"][i];
        assert_eq!(m["machine"], *id);
        assert_eq!(m["local"], false);
        assert_eq!(m["turns"], true);
        let s = &result["sessions"][i];
        assert_eq!(s["machine"], *id);
        assert_eq!(s["title"], format!("task-{id}"));
        assert_eq!(s["cards"], json!([]));
        assert_eq!(s["turns"][0]["start"], lab.now - 200 + i as i64 * 100);
        assert_eq!(s["turns"][0]["state"], "done");
        assert_eq!(s["turns"][0]["landings"], json!([]));
    }
}

#[test]
fn first_parent_landings_follow_version_time_and_missing_versions_use_landing_time() {
    let lab = Lab::new();
    let base = lab.commit(None, lab.now - 300, "plain", &[]);
    let mut parent = base.clone();
    let mut landed = vec![];
    for i in 0..2 {
        let version = lab.commit(
            Some(&base),
            lab.now - 195 + i,
            "draft\n\nAigit-Agent: codex/s",
            &[("v", "1")],
        );
        let msg = format!(
            "land {i}\n\nAigit-Change: c{i}\nAigit-Version: {version}\nAigit-Machine: a box-a\nAigit-Agent: codex/s"
        );
        parent = lab.commit(
            Some(&parent),
            lab.now - 90 + i,
            &msg,
            &[("f", &i.to_string())],
        );
        landed.push(parent.clone());
    }
    let missing = format!(
        "gone\n\nAigit-Change: c3\nAigit-Version: {}\nAigit-Machine: a box-a\nAigit-Agent: codex/s",
        "f".repeat(40)
    );
    let head = lab.commit(Some(&parent), lab.now - 5, &missing, &[]);
    lab.repo.update_ref("refs/heads/trunk", &head).unwrap();
    let mut sheet = lab.report("a", &[lab.now - 200, lab.now - 100]);
    sheet.branch = "trunk".into();
    sheet.main = head.clone();
    let draft = lab.commit(
        Some(&head),
        lab.now - 2,
        "open\n\nAigit-Agent: codex/s",
        &[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")],
    );
    sheet.changes.insert(
        "c4".into(),
        ChangeEntry {
            latest: Some(draft),
            ..Default::default()
        },
    );
    lab.push(&sheet);
    let view = lab.work();
    let lanes = view["sessions"].as_array().unwrap();
    let s = lanes.iter().find(|s| s["session"] == "s").unwrap();
    let first = s["turns"][0]["landings"].as_array().unwrap();
    assert_eq!(first.len(), 2);
    for (i, l) in first.iter().enumerate() {
        assert_eq!(l["commit"], landed[i]);
        assert_eq!(l["files"], json!(["f"]));
        assert_eq!(l["shared"], true);
    }
    assert_eq!(s["turns"][1]["landings"][0]["commit"], head);
    assert_eq!(s["changes"][0]["title"], "a、b 等 4 个文件");
    assert_eq!(s["changes"][0]["turn"], lab.now - 100);
    let unknown = lanes.iter().find(|s| s["session"] == "").unwrap();
    assert_eq!(unknown["changes"][0]["landings"][0]["commit"], base);
    assert_eq!(unknown["changes"][0]["landings"][0]["subject"], "plain");
}

#[test]
fn bad_sheets_and_facts_are_isolated_and_empty_reports_are_distinct() {
    let lab = Lab::new();
    let bad = lab.commit(None, lab.now, "bad", &[("manifest.json", "{")]);
    lab.repo
        .update_ref(&refs::machine_ref("bad"), &bad)
        .unwrap();
    let mut future = lab.sheet("future");
    future.format = 99;
    lab.push(&future);
    for (id, content) in [
        ("broken", "{"),
        ("new", r#"{"format":99,"clock":0,"messages":{}}"#),
    ] {
        let mut sheet = lab.sheet(id);
        sheet
            .facts
            .insert("message".into(), lab.blob(content.as_bytes()));
        lab.push(&sheet);
    }
    lab.push(&lab.report("ok", &[lab.now - 10]));
    lab.push(&lab.report("empty", &[]));
    lab.push(&lab.sheet("none"));
    let gone = ForgottenManifest::new("gone".into(), None, lab.now, lab.now);
    let oid = manifest::write_forgotten_commit(&lab.repo, &gone).unwrap();
    lab.repo
        .update_ref(&refs::machine_ref("gone"), &oid)
        .unwrap();
    let v = lab.work();
    let machines = v["machines"].as_array().unwrap();
    let errors = v["errors"].as_array().unwrap();
    assert_eq!(machines.len(), 7);
    assert_eq!(errors.len(), 4);
    for id in ["bad", "future", "broken", "new"] {
        assert!(machines.iter().any(|m| m["machine"] == id));
        assert!(errors.iter().any(|e| e["machine"] == id));
    }
    assert_eq!(
        machines.iter().find(|m| m["machine"] == "empty").unwrap()["turns"],
        true
    );
    assert_eq!(
        machines.iter().find(|m| m["machine"] == "none").unwrap()["turns"],
        false
    );
    assert_eq!(v["sessions"][0]["title"], "task-ok");
}

#[test]
fn forgotten_machine_does_not_reappear_through_its_old_landings() {
    let lab = Lab::new();
    let head = lab.commit(
        None,
        lab.now,
        "land\n\nAigit-Change: c1\nAigit-Machine: gone box",
        &[],
    );
    lab.repo.update_ref("refs/heads/main", &head).unwrap();
    let gone = ForgottenManifest::new("gone".into(), None, lab.now, lab.now);
    let oid = manifest::write_forgotten_commit(&lab.repo, &gone).unwrap();
    lab.repo
        .update_ref(&refs::machine_ref("gone"), &oid)
        .unwrap();
    let view = lab.work();
    assert!(
        view["machines"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["machine"] != "gone")
    );
    assert_eq!(
        view["sessions"][0]["changes"][0]["landings"][0]["commit"],
        head
    );
}

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn serve(lab: &Lab) -> (Server, SocketAddr) {
    let mut server = Server(
        Command::new(site_bin())
            .arg("serve")
            .arg(&lab.repo.common_dir)
            .args(["--listen", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let addr = line
        .trim()
        .strip_prefix("http://")
        .unwrap()
        .trim_end_matches('/')
        .parse()
        .unwrap();
    (server, addr)
}

fn connect(addr: SocketAddr, host: &str, path: &str) -> BufReader<TcpStream> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(TIMEOUT)).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    BufReader::new(stream)
}

fn next_work(stream: &mut BufReader<TcpStream>) -> Value {
    let mut event = false;
    loop {
        let mut line = String::new();
        assert!(stream.read_line(&mut line).unwrap() > 0);
        if event {
            return serde_json::from_str(line.strip_prefix("data: ").unwrap()).unwrap();
        }
        event = line.trim() == "event: work";
    }
}

#[test]
fn connected_page_receives_new_sheet() {
    let lab = Lab::new();
    lab.push(&lab.sheet("a"));
    let (_server, addr) = serve(&lab);
    let mut stream = connect(addr, "localhost", "/api/stream");
    let first = next_work(&mut stream);
    let writer = Lab::new();
    writer.push(&writer.report("a", &[lab.now - 20]));
    let destination = lab.repo.common_dir.to_str().unwrap();
    writer
        .repo
        .checked(&["push", "--force", destination, &refs::machine_ref("a")])
        .unwrap();
    let next = next_work(&mut stream);
    assert!(next["rev"].as_u64() > first["rev"].as_u64());
    let (status, body) = http::call(addr, "GET", "/api/work", &[], TIMEOUT).unwrap();
    assert_eq!(status, 200);
    assert!(!body.contains(SECRET));
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["sessions"][0]["title"], "task-a");
    assert_eq!(v["sessions"], lab.work()["sessions"]);
}

#[test]
fn only_local_gets_and_declared_routes() {
    let lab = Lab::new();
    let invalid = Command::new(site_bin())
        .arg("serve")
        .arg(&lab.repo.common_dir)
        .args(["--listen", "0.0.0.0:0", "--json"])
        .output()
        .unwrap();
    assert!(!invalid.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&invalid.stdout).unwrap()["ok"],
        false
    );
    let (_server, addr) = serve(&lab);
    let mut line = String::new();
    connect(addr, "other.invalid", "/api/work")
        .read_line(&mut line)
        .unwrap();
    assert!(line.starts_with("HTTP/1.1 403 "));
    for (method, path, expected) in [
        ("GET", "/", 200),
        ("GET", "/work.css", 200),
        ("GET", "/work.js", 200),
        ("GET", "/api/health", 200),
        ("POST", "/api/work", 405),
        ("PUT", "/api/stream", 405),
        ("GET", "/overview", 404),
        ("GET", "/api/turn", 404),
    ] {
        let (status, body) = http::call(addr, method, path, &[], TIMEOUT).unwrap();
        assert_eq!(status, expected, "{path}");
        if path == "/" {
            assert!(body.contains("这里不算冲突"));
        }
    }
}
