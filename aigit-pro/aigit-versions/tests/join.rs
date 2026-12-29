use aigit_plugin_kit::testing::TestRepo;
use serde_json::json;
use std::path::Path;

const CHANGE: &str = "abcdef0123456789";

fn setup() -> TestRepo {
    let bin = env!("CARGO_BIN_EXE_aigit-versions");
    let lab = TestRepo::new("versions", "join", bin);
    lab.link_bin(bin, "aigit-versions");
    lab.write(&lab.repo, "shared", "old\n\n\n\nend\n");
    lab.git(&lab.repo, &["add", "."]);
    lab.git(&lab.repo, &["commit", "-qm", "base"]);
    lab.init_aigit();
    lab
}

fn receive(lab: &TestRepo, text: &str) -> String {
    let dir = &lab.repo;
    lab.write(dir, "shared", text);
    lab.write(dir, "remote", "remote only\n");
    lab.git(dir, &["add", "."]);
    let tree = lab.git(dir, &["write-tree"]);
    let message = format!("draft\n\nAigit-Change: {CHANGE}");
    let version = lab.git(
        dir,
        &[
            "commit-tree",
            &tree,
            "-p",
            &lab.main_commit(),
            "-m",
            &message,
        ],
    );
    let request = json!({"protocol":2,"op":"publish","change":CHANGE,"commit":version,
        "dir":{"machine":"peer"}});
    let out = lab.aigit_raw(dir, &["request"], &[], Some(request.to_string().as_bytes()));
    assert_eq!(out.json["ok"], true, "{out:?}");
    version
}

fn join(lab: &TestRepo, dir: &Path, id: &str) -> serde_json::Value {
    lab.aigit(dir, &["versions", "join", id])
}

#[test]
fn joins_exact_remote_version_and_keeps_local_edits_on_refresh() {
    let lab = setup();
    let dir = lab.connect("here");
    lab.write(&dir, "shared", "old\n\n\n\nlocal\n");
    lab.write(&dir, "local", "local only\n");
    let first = receive(&lab, "remote\n\n\n\nend\n");
    let answer = join(&lab, &dir, &CHANGE[..8]);
    assert_eq!(
        answer["source"],
        json!({"change":CHANGE,"machine":"peer","version":first})
    );
    assert_eq!(lab.read(&dir, "shared"), "remote\n\n\n\nlocal\n");
    assert_eq!(lab.read(&dir, "remote"), "remote only\n");
    assert_eq!(lab.read(&dir, "local"), "local only\n");
    let version = answer["version"].as_str().unwrap();
    let message = lab.git(&dir, &["show", "-s", "--format=%B", version]);
    assert!(message.contains(&format!("Aigit-Label: versions-join-{CHANGE}=peer:{first}")));
    assert_eq!(join(&lab, &dir, CHANGE)["version"], version);
    let second = receive(&lab, "new\n\n\n\nend\n");
    let updated = join(&lab, &dir, CHANGE);
    assert_eq!(updated["source"]["version"], second);
    assert_eq!(updated["change"], answer["change"]);
    assert_eq!(lab.read(&dir, "shared"), "new\n\n\n\nlocal\n");
    assert_eq!(
        lab.git(
            &dir,
            &[
                "show",
                &format!("{}:shared", updated["version"].as_str().unwrap())
            ]
        ),
        "new\n\n\n\nlocal"
    );
}

#[test]
fn refuses_conflicts_local_changes_and_closed_sources() {
    let lab = setup();
    let dir = lab.connect("here");
    lab.write(&dir, "shared", "local\n\n\n\nend\n");
    let local = lab.aigit(&dir, &["publish"]);
    let id = local["status"]["change"]["id"].as_str().unwrap();
    receive(&lab, "remote\n\n\n\nend\n");
    for (id, code) in [(id, "local_change"), (CHANGE, "conflict")] {
        let out = lab.aigit_raw(&dir, &["versions", "join", id], &[], None);
        assert_eq!(out.json["error"], code, "{out:?}");
        assert_eq!(lab.read(&dir, "shared"), "local\n\n\n\nend\n");
        assert!(!dir.join("remote").exists());
    }
    lab.aigit(&lab.repo, &["close", CHANGE]);
    let out = lab.aigit_raw(&dir, &["versions", "join", CHANGE], &[], None);
    assert_eq!(out.json["error"], "closed", "{out:?}");
}

#[test]
fn old_draft_applies_only_its_changes_to_a_newer_directory_base() {
    let lab = setup();
    let incoming = receive(&lab, "remote\n\n\n\nend\n");
    let other = lab.connect("trunk");
    lab.write(&other, "shared", "old\n\n\n\ntrunk\n");
    lab.write(&other, "trunk", "new on main\n");
    lab.aigit(&other, &["land"]);
    lab.settle();
    let dir = lab.connect("here");
    let answer = join(&lab, &dir, CHANGE);
    assert_eq!(answer["source"]["version"], incoming);
    assert_eq!(lab.read(&dir, "shared"), "remote\n\n\n\ntrunk\n");
    assert_eq!(lab.read(&dir, "trunk"), "new on main\n");
    let local = answer["version"].as_str().unwrap();
    assert_eq!(
        lab.git(&dir, &["rev-parse", &format!("{local}^")]),
        lab.main_commit()
    );
    assert_eq!(
        lab.git(&dir, &["diff", "--name-only", &lab.main_commit(), local]),
        "remote\nshared"
    );
}
