//! Center-owned `--title` / `--label` behavior (W03 #1/#3): never stored in
//! `aigit-work.json`, no drift between `dirs`/`show`/`status`, clean clearing
//! across close/new/abandon/land, and failed-command isolation (migrated and
//! refactored from `workdir_describe_and_labels.rs`).
mod common;

use common::{Lab, landed};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

fn work_json_path(lab: &Lab, dir: &Path) -> PathBuf {
    PathBuf::from(lab.git(dir, &["rev-parse", "--absolute-git-dir"])).join("aigit-work.json")
}

fn read_work_json(lab: &Lab, dir: &Path) -> Value {
    serde_json::from_slice(&fs::read(work_json_path(lab, dir)).unwrap()).unwrap()
}

fn assert_no_local_meta(st: &Value) {
    assert!(
        st.get("title").is_none(),
        "aigit-work.json must not store title: {st}"
    );
    assert!(
        st.get("labels").is_none(),
        "aigit-work.json must not store labels: {st}"
    );
}

/// W03 #3: `aigit-work.json` omits `title`/`labels`;
/// `dirs`, `show`, and `status` always agree with the center after external updates.
#[test]
fn dirs_and_show_share_center_title_and_labels_without_local_drift() {
    let lab = Lab::new("desc-w03-3-center-meta");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "v1");
    let p1 = lab.ok(&w1, &["publish", "--title", "T1", "--label", "env=old"]);
    let c1 = lab.change(&w1);
    let v1 = p1["published"].as_str().unwrap().to_string();
    let base = p1["base"].as_str().unwrap().to_string();
    assert_no_local_meta(&read_work_json(&lab, &w1));

    // Collaborator updates title and labels on the center directly.
    let v1_tree = lab.git(&repo, &["rev-parse", &format!("{v1}^{{tree}}")]);
    let msg = format!("T2\n\nAigit-Change: {c1}\nAigit-Previous: {v1}\nAigit-Label: env=new\n");
    let v2 = lab.git(&repo, &["commit-tree", &v1_tree, "-p", &base, "-m", &msg]);
    let r = lab.request(json!({
        "op": "publish", "change": c1, "commit": v2, "expect": {"latest": v1}, "title": "T2",
    }));
    assert_eq!(r.code, 0, "{}", r.out);

    let shown = lab.ok(&repo, &["show", &c1]);
    let dirs = lab.ok(&repo, &["dirs"]);
    let w1_dir = dirs["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["change"] == c1.as_str())
        .expect("w1 in dirs");
    assert_eq!(w1_dir["title"], "T2", "{w1_dir}");
    assert_eq!(w1_dir["labels"], json!({"env": "new"}), "{w1_dir}");
    assert_eq!(w1_dir["title"], shown["change"]["title"]);
    assert_eq!(w1_dir["labels"], shown["version"]["labels"]);

    // Plain sync keeps center's T2 / env=new without writing local title/labels.
    lab.set_line(&w1, "f.txt", 3, "v3");
    let synced = lab.ok(&w1, &["sync"]);
    assert_eq!(synced["status"]["change"]["title"], "T2", "{synced}");
    assert_eq!(
        synced["status"]["version"]["labels"],
        json!({"env": "new"}),
        "{synced}"
    );
    assert_no_local_meta(&read_work_json(&lab, &w1));
}

#[test]
fn forget_clears_labels_across_land_catch_up_close_new_and_abandon() {
    let lab = Lab::new("desc-clear-labels");
    let w1 = lab.connect("w1");

    // Blocking `land`.
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--label", "env=prod", "--label", "a=1"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();
    lab.write(&w1, "g.txt", "next\n");
    let c2 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c2])["version"]["labels"],
        json!({})
    );

    // Auto-close via `catch_up`.
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.ok(&w1, &["publish", "--label", "tier=canary"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&lab.repo(), &["queue", "run"]);
    lab.write(&w1, "h.txt", "after catchup\n");
    let c3 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c3])["version"]["labels"],
        json!({})
    );

    // `close`, `new`, `abandon`.
    lab.ok(&w1, &["publish", "--label", "via=close"]);
    lab.ok(&w1, &["close"]);
    lab.write(&w1, "i.txt", "after close\n");
    let c4 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c4])["version"]["labels"],
        json!({})
    );

    lab.ok(&w1, &["publish", "--label", "via=new"]);
    lab.ok(&w1, &["new"]);
    let c5 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c5])["version"]["labels"],
        json!({})
    );

    lab.ok(&w1, &["publish", "--label", "via=abandon"]);
    lab.ok(&w1, &["abandon"]);
    lab.write(&w1, "j.txt", "after abandon\n");
    let c6 = lab.ok(&w1, &["publish"])["status"]["change"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        lab.ok(&lab.repo(), &["show", &c6])["version"]["labels"],
        json!({})
    );
}

#[test]
fn explicit_title_and_labels_survive_externally_closed_change() {
    let lab = Lab::new("desc-ext-close");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(
        &w1,
        &["publish", "--title", "old-title", "--label", "old=1"],
    );
    let c1 = lab.change(&w1);
    lab.ok(&repo, &["close", &c1]);

    lab.set_line(&w1, "f.txt", 3, "three");
    let p2 = lab.ok(
        &w1,
        &["publish", "--title", "fresh-title", "--label", "fresh=2"],
    );
    let c2 = p2["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c2, c1);
    assert_eq!(p2["status"]["change"]["title"], "fresh-title");
    assert_eq!(p2["status"]["version"]["labels"], json!({"fresh": "2"}));

    // Unchanged files after external close: no orphan ref under c2.
    let c2_refs_before = lab.git(&repo, &["for-each-ref", &format!("refs/aigit/v/{c2}/")]);
    lab.ok(&repo, &["close", &c2]);
    let p3 = lab.ok(
        &w1,
        &["publish", "--title", "fresh-no-edit", "--label", "k=v"],
    );
    let c3 = p3["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c3, c2);
    assert_eq!(p3["status"]["change"]["title"], "fresh-no-edit");
    assert_eq!(p3["status"]["version"]["labels"], json!({"k": "v"}));
    assert_eq!(
        lab.git(&repo, &["for-each-ref", &format!("refs/aigit/v/{c2}/")]),
        c2_refs_before
    );

    lab.ok(&repo, &["close", &c3]);
    let s4 = lab.ok(
        &w1,
        &["sync", "--title", "fresh-sync", "--label", "mode=sync"],
    );
    assert_ne!(s4["status"]["change"]["id"], c3.as_str());
    assert_eq!(s4["status"]["change"]["title"], "fresh-sync");
    assert_eq!(s4["status"]["version"]["labels"], json!({"mode": "sync"}));
}

#[test]
fn spread_does_not_restore_a_replaced_change_or_lose_the_next_title() {
    let lab = Lab::new("desc-spread-new");
    let repo = lab.repo();
    let (w0, w1, w2) = (lab.connect("w0"), lab.connect("w1"), lab.connect("w2"));
    lab.write(&w2, "g.txt", "local edit\n");
    let old = lab.quiet(&w2, &["publish", "--title", "old-task"]);
    let c1 = old["status"]["change"]["id"].as_str().unwrap();
    lab.quiet(&w2, &["hold", "h1", "--for", "600"]);
    lab.set_line(&w1, "f.txt", 2, "peer");
    assert!(landed(&lab.quiet(&w1, &["land", "-m", "peer"])));

    // The pause makes spread sequential. It has prefetched C1 while following
    // w0, but has yet to lock w2 and read the state saved by `new`.
    let gate = lab.root.join("spread-gate");
    fs::create_dir(&gate).unwrap();
    let pause = format!("catch_up_before_finalize={}", gate.display());
    std::thread::scope(|s| {
        let runner = s.spawn(|| {
            lab.run(
                &repo,
                &["queue", "run"],
                &[("AIGIT_NO_RUNNER", "1"), ("AIGIT_TEST_PAUSE", &pause)],
                None,
            )
        });
        lab.wait_until("spread paused in w0", || {
            gate.join("reached").exists() || runner.is_finished()
        });
        assert!(read_work_json(&lab, &w0)["merging"].is_object());
        lab.quiet(&w2, &["hold", "--release", "h1"]);
        let new = lab.quiet(&w2, &["new", "brand-new-task"]);
        assert_eq!(new["closed"], c1);
        let before = read_work_json(&lab, &w2);
        assert!(before["change"].is_null());
        assert_eq!(before["next_title"], "brand-new-task");
        lab.wait_until("spread finished following all directories", || {
            if fs::remove_file(gate.join("reached")).is_ok() {
                fs::write(gate.join("go"), "").unwrap();
            }
            runner.is_finished()
        });
        let run = runner.join().unwrap();
        assert_eq!(run.code, 0, "{} {}", run.out, run.err);
    });

    let pending = read_work_json(&lab, &w2);
    assert_eq!(lab.line(&w2, "f.txt", 2), "peer");
    assert_eq!(lab.read(&w2, "g.txt"), "local edit\n");
    let first = lab.quiet(&w2, &["publish"]);
    let c2 = first["status"]["change"]["id"].as_str().unwrap();
    assert_ne!(c2, c1);
    let closed = lab.quiet(&repo, &["show", c1]);
    assert_eq!(closed["change"]["state"], "closed");
    assert_eq!(closed["change"]["close_reason"], "replaced");
    assert_eq!(closed["dir"]["attached"], false);
    assert_eq!(closed["change"]["title"], "old-task");
    assert_eq!(closed["version"]["commit"], old["published"]);
    let current = lab.quiet(&repo, &["show", c2]);
    assert_eq!(current["change"]["state"], "open");
    assert_eq!(current["dir"]["attached"], true);
    assert_eq!(current["version"]["seq"], 1);
    assert_eq!(current["version"]["commit"], first["published"]);
    assert_eq!(
        current["change"]["title"], "brand-new-task",
        "C1={c1}, {pending}"
    );
    assert!(pending["change"].is_null(), "{pending}");
    assert_eq!(pending["next_title"], "brand-new-task");
    let saved = read_work_json(&lab, &w2);
    assert_eq!(saved["change"], c2);
    assert!(saved.get("next_title").is_none());
}

#[test]
fn describe_flags_never_resurrect_after_paused_land_or_merge() {
    let lab = Lab::new("desc-pause-no-leak");
    lab.hook("cat > /dev/null; exit 0");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    lab.set_line(&w1, "f.txt", 2, "two");
    let gate = lab.root.join("land-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("work_landed={}", gate.display());
    let land_res = std::thread::scope(|s| {
        let landing = s.spawn(|| {
            lab.run(
                &w1,
                &[
                    "land",
                    "--title",
                    "LANDED-TITLE",
                    "--label",
                    "landed=secret",
                ],
                &[
                    ("AIGIT_NO_RUNNER", "1"),
                    ("AIGIT_TEST_PAUSE", pause.as_str()),
                ],
                None,
            )
        });
        lab.wait_until("enqueued", || {
            !lab.quiet(&repo, &["queue", "ls"])["entries"]
                .as_array()
                .unwrap()
                .is_empty()
                || landing.is_finished()
        });
        lab.quiet(&repo, &["queue", "run"]);
        lab.wait_until("paused", || {
            gate.join("reached").exists() || landing.is_finished()
        });
        let cid = read_work_json(&lab, &w1)["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.ok(&repo, &["close", &cid]);
        lab.write(&w1, "brand_new.txt", "unrelated\n");
        fs::write(gate.join("go"), "").unwrap();
        landing.join().unwrap()
    });
    assert_eq!(land_res.code, 0, "{} {}", land_res.out, land_res.err);
    lab.settle();
    let st = lab.ok(&w1, &["status"]);
    assert_ne!(st["status"]["change"]["title"], "LANDED-TITLE");
    assert_eq!(st["status"]["version"]["labels"], json!({}));
}

#[test]
fn describe_flags_never_leak_on_sync_merge_close_clean_land_or_plain_worktree() {
    let lab = Lab::new("desc-no-leak-clean");
    let repo = lab.repo();
    let (w2, w3) = (lab.connect("w2"), lab.connect("w3"));

    // Sync paused at merge while externally closed.
    lab.set_line(&w2, "f.txt", 9, "nine");
    lab.set_line(&w3, "f.txt", 1, "one-w3");
    assert!(landed(&lab.ok(&w3, &["land"])));
    lab.settle();
    let gate = lab.root.join("merge-gate");
    fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge={}", gate.display());
    let sync_res = std::thread::scope(|s| {
        let syncing = s.spawn(|| {
            lab.run(
                &w2,
                &["sync", "--title", "SYNC-LEAK", "--label", "sl=1"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                None,
            )
        });
        lab.wait_until("paused", || {
            gate.join("reached").exists() || syncing.is_finished()
        });
        let cid = read_work_json(&lab, &w2)["change"]
            .as_str()
            .unwrap()
            .to_string();
        lab.ok(&repo, &["close", &cid]);
        fs::write(gate.join("go"), "").unwrap();
        syncing.join().unwrap()
    });
    assert_eq!(sync_res.code, 0, "{}", sync_res.out);
    assert_ne!(sync_res.json["status"]["change"]["title"], "SYNC-LEAK");
    assert_eq!(sync_res.json["status"]["version"]["labels"], json!({}));
    lab.ok(&w2, &["abandon"]);

    // Clean directory failing `land --title ... --label ...`.
    let failed = lab.run(
        &w2,
        &["land", "--title", "FAIL-LAND", "--label", "fl=1"],
        &[],
        None,
    );
    assert_eq!(failed.json["error"], "nothing");
    assert_no_local_meta(&read_work_json(&lab, &w2));

    // Plain unenlisted git worktree: failing publish with describe must not enlist.
    let plain = lab.root.join("plain");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "plain",
            plain.to_str().unwrap(),
        ],
    );
    let wf = work_json_path(&lab, &plain);
    let bad = lab.run(
        &plain,
        &[
            "publish",
            "--path",
            "../outside",
            "--title",
            "DIRTY",
            "--label",
            "d=1",
        ],
        &[],
        None,
    );
    assert_eq!(bad.json["error"], "path");
    assert!(!wf.exists());
}

#[test]
fn empty_title_resets_to_default_and_same_tree_stale_honors_describe() {
    let lab = Lab::new("desc-empty-and-stale");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--title", "custom-title"]);
    assert_no_local_meta(&read_work_json(&lab, &w1));

    let cleared = lab.ok(&w1, &["publish", "--title", ""]);
    assert!(cleared["published"].is_string(), "{cleared}");
    assert_eq!(cleared["status"]["change"]["title"], "w1", "{cleared}");

    // Same-tree stale recovery with explicit --title / --label preserves center labels.
    let wf = work_json_path(&lab, &w1);
    let saved_v1 = fs::read(&wf).unwrap();
    lab.set_line(&w1, "f.txt", 2, "v2");
    lab.ok(&w1, &["publish", "--title", "second", "--label", "stage=2"]);
    fs::write(&wf, &saved_v1).unwrap();

    let updated = lab.ok(
        &w1,
        &[
            "publish",
            "--title",
            "recovered-title",
            "--label",
            "rec=yes",
        ],
    );
    assert!(updated["published"].is_string(), "{updated}");
    assert_eq!(updated["status"]["change"]["title"], "recovered-title");
    assert_eq!(updated["status"]["version"]["labels"]["rec"], "yes");
    assert_eq!(updated["status"]["version"]["labels"]["stage"], "2");
}
