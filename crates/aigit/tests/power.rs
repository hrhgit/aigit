//! After a power cut. The center may lose its newest writes (SQLite does not
//! wait for each to reach the disk, as git does not), and a work directory's
//! own file may be cut short. What is lost is worked out again; nothing is
//! taken for something it is not.
mod common;

use common::Lab;
use serde_json::json;
use std::fs;
use std::path::Path;

fn versions(lab: &Lab, change: &str) -> Vec<String> {
    let r = lab.request(json!({"op": "show", "id": change}));
    let all = r.json["all_versions"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    all.iter()
        .map(|v| v["commit"].as_str().unwrap_or("").to_string())
        .collect()
}

fn db(lab: &Lab) -> rusqlite::Connection {
    rusqlite::Connection::open(lab.data().join("state.db")).unwrap()
}

/// A work directory with two versions recorded: line 2, then line 3.
fn two_versions(lab: &Lab) -> (std::path::PathBuf, String, Vec<String>) {
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    lab.set_line(&w, "f.txt", 3, "three");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let had = versions(lab, &change);
    assert_eq!(had.len(), 2);
    (w, change, had)
}

fn shows(lab: &Lab, version: &str, line: &str) -> bool {
    let text = lab.git(&lab.repo(), &["show", &format!("{version}:f.txt")]);
    text.lines().any(|l| l == line)
}

// 断电丢了中心最近记下的那一版，工作目录里还记着它：不把中心剩下的旧版当成别人发的新版并进文件
// （那样文件会退回去），而是从中心有的那一版接着，把现在的文件再记一次。
#[test]
fn a_version_the_center_lost_is_recorded_again() {
    let lab = Lab::new("lost-version");
    let (w, change, had) = two_versions(&lab);
    db(&lab)
        .execute("DELETE FROM versions WHERE commit_sha=?1", [&had[1]])
        .unwrap();

    let r = lab.ok(&w, &["sync"]);
    assert_eq!(lab.read(&w, "f.txt").lines().nth(2), Some("three"), "{r}");
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?}");
    assert_eq!(now[0], had[0]);
    assert!(shows(&lab, &now[1], "three"), "the files as they are");
}

// 同样的事，这回是只记版本的 aigit publish，文件也又改过了。
#[test]
fn a_version_the_center_lost_is_recorded_again_by_publish() {
    let lab = Lab::new("lost-version-publish");
    let (w, change, had) = two_versions(&lab);
    db(&lab)
        .execute("DELETE FROM versions WHERE commit_sha=?1", [&had[1]])
        .unwrap();

    lab.set_line(&w, "f.txt", 4, "four");
    lab.ok(&w, &["publish"]);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?}");
    assert!(shows(&lab, &now[1], "three") && shows(&lab, &now[1], "four"));
}

// 中心连这个改动都丢了：用同一个改动号重新记。
#[test]
fn a_change_the_center_lost_is_recorded_again() {
    let lab = Lab::new("lost-change");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let change = lab.change(&w);
    let db = db(&lab);
    db.execute("DELETE FROM versions WHERE change_id=?1", [&change])
        .unwrap();
    db.execute("DELETE FROM changes WHERE id=?1", [&change])
        .unwrap();

    lab.ok(&w, &["sync"]);
    assert_eq!(lab.change(&w), change);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 1, "{now:?}");
    assert!(shows(&lab, &now[0], "two"));
}

// 工作目录自己记事的文件读不了（断电时写了一半）：不当成新目录另起一个改动，接着做原来那个；
// 读不了的文件改个名留着。
#[test]
fn a_state_file_cut_short_keeps_its_change() {
    let lab = Lab::new("state-cut");
    let (w, change, _) = two_versions(&lab);
    let gitdir = lab.git(&w, &["rev-parse", "--absolute-git-dir"]);
    let file = Path::new(&gitdir).join("aigit-work.json");
    fs::write(&file, "{\"change\": \"").unwrap();

    let r = lab.run(&w, &["status"], &[], None);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert!(r.err.contains("aigit-work.json"), "said so: {}", r.err);
    assert_eq!(
        r.json["status"]["change"]["id"],
        change.as_str(),
        "{}",
        r.out
    );
    assert!(Path::new(&gitdir).join("aigit-work.json.bad").exists());

    // Found again, it takes the change's first version for its own (one of
    // its versions may be a helper's), and what came after is taken in.
    lab.set_line(&w, "f.txt", 8, "eight");
    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["pending"], serde_json::json!([]), "{r}");
    assert_eq!(lab.change(&w), change);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 3, "{now:?}");
    assert!(shows(&lab, &now[2], "three") && shows(&lab, &now[2], "eight"));
}

// 事件的序号交出去之前先落盘：断电不会把交出去的序号收回来再给别的事件。
#[test]
fn event_numbers_are_on_the_disk_before_they_are_handed_out() {
    let lab = Lab::new("events-durable");
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    lab.ok(&w, &["publish"]);
    let newest: i64 = db(&lab)
        .query_row("SELECT MAX(seq) FROM events", [], |r| r.get(0))
        .unwrap();
    let durable = |lab: &Lab| -> Option<String> {
        db(lab)
            .query_row(
                "SELECT value FROM meta WHERE key='events_durable'",
                [],
                |r| r.get(0),
            )
            .ok()
    };
    // Commands may have handed some out already: start again from none.
    db(&lab)
        .execute("DELETE FROM meta WHERE key='events_durable'", [])
        .unwrap();
    // Asking from past the end hands out nothing and promises nothing.
    lab.request(json!({"op": "events", "since": newest + 100}));
    assert_eq!(durable(&lab), None);
    let r = lab.request(json!({"op": "events", "since": 0}));
    assert_eq!(r.json["next"], newest, "{}", r.out);
    assert_eq!(durable(&lab), Some(newest.to_string()));
}

/// A version made by someone other than the author: `file` with `content`,
/// on the files of `on`, on top of `base`.
fn helper_version(
    lab: &Lab,
    change: &str,
    on: &str,
    base: &str,
    file: &str,
    content: &str,
) -> String {
    use std::process::Stdio;
    let repo = lab.repo();
    let index = lab.root.join("helper-index");
    let git = |args: &[&str], stdin: Option<&str>| -> String {
        let mut c = std::process::Command::new("git");
        c.current_dir(&repo)
            .args(args)
            .env("GIT_INDEX_FILE", &index)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"));
        c.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = c.spawn().unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.unwrap_or("").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["read-tree", on], None);
    let blob = git(&["hash-object", "-w", "--stdin"], Some(content));
    let entry = format!("100644,{blob},{file}");
    git(&["update-index", "--add", "--cacheinfo", &entry], None);
    let tree = git(&["write-tree"], None);
    let message = format!("helper\n\nAigit-Change: {change}\n");
    git(&["commit-tree", &tree, "-p", base], Some(&message))
}

// 中心丢了这个目录最近记的一版，之后帮手在中心还有的那一版上又发了一版：作者 sync 时把帮手改的
// 接进文件，自己的也留着，不拿自己的文件盖掉帮手的。
#[test]
fn a_helpers_version_on_what_the_center_kept_is_taken_in() {
    let lab = Lab::new("lost-then-helper");
    let (w, change, had) = two_versions(&lab);
    db(&lab)
        .execute("DELETE FROM versions WHERE commit_sha=?1", [&had[1]])
        .unwrap();
    let v1 = &had[0];
    let repo = lab.repo();
    let base = lab.git(&repo, &["rev-parse", &format!("{v1}^")]);
    let text = lab.git(&repo, &["show", &format!("{v1}:f.txt")]);
    let mut lines: Vec<&str> = text.lines().collect();
    lines[4] = "helper";
    let content = lines.join("\n") + "\n";
    let helper = helper_version(&lab, &change, v1, &base, "f.txt", &content);
    let r =
        lab.request(json!({"op": "publish", "change": change, "commit": helper, "previous": v1}));
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);

    let r = lab.ok(&w, &["sync"]);
    assert_eq!(r["pending"], json!([]), "{r}");
    assert_eq!(lab.line(&w, "f.txt", 5), "helper", "{r}");
    assert_eq!(lab.line(&w, "f.txt", 3), "three");
    let now = versions(&lab, &change);
    let newest = now.last().unwrap();
    assert!(
        shows(&lab, newest, "helper") && shows(&lab, newest, "three"),
        "{now:?}"
    );
}

// 中心丢了最近一版，文件也没再改：publish 照样把现在的文件补记上，不因为“和上次记的一样”就不记。
#[test]
fn a_lost_version_is_recorded_again_with_nothing_changed() {
    let lab = Lab::new("lost-version-same");
    let (w, change, had) = two_versions(&lab);
    db(&lab)
        .execute("DELETE FROM versions WHERE commit_sha=?1", [&had[1]])
        .unwrap();
    let r = lab.ok(&w, &["publish"]);
    let now = versions(&lab, &change);
    assert_eq!(now.len(), 2, "{now:?} {r}");
    assert!(shows(&lab, &now[1], "three"));
}

// 排队号交出去之前先落盘：断电不会把交出去的号收回来，再给别的请求。
#[test]
fn queue_numbers_are_on_the_disk_before_they_are_handed_out() {
    let lab = Lab::new("queue-durable");
    let durable = |lab: &Lab| -> i64 {
        db(lab)
            .query_row(
                "SELECT value FROM meta WHERE key='queue_durable'",
                [],
                |r| r.get::<_, String>(0),
            )
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    let w = lab.connect("w1");
    lab.set_line(&w, "f.txt", 2, "two");
    let r = lab.quiet(&w, &["land", "--no-wait"]);
    let first = r["entry"]["entry"].as_i64().unwrap();
    assert!(durable(&lab) >= first, "{r}");
    // Read from the answer: asking `status` would start a runner, and the
    // run below could find it at work and return before the landing.
    let c = r["entry"]["change"].as_str().unwrap().to_string();
    lab.quiet(&lab.repo(), &["queue", "run"]);
    // The same for a request with an id of its own, whose answer is kept with it.
    let r = lab.request(json!({"op": "revert", "change": c, "request_id": "r"}));
    let second = r.json["entry"].as_i64().unwrap();
    assert!(second > first, "{}", r.out);
    assert!(durable(&lab) >= second, "{}", r.out);
}
