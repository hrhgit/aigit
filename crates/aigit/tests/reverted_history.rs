mod common;
use common::Lab;

#[test]
fn history_lists_only_the_twenty_newest_undo_commits() {
    let lab = Lab::new("reverted-history-cap");
    let w = lab.connect("author");
    let mut landings = Vec::new();
    for i in 0..22 {
        lab.write(&w, "item.txt", &format!("v{i}"));
        let landing = lab.quiet(&w, &["land"])["entry"]["candidate"]
            .as_str()
            .unwrap()
            .to_owned();
        lab.quiet(&w, &["revert", &landing]);
        lab.quiet(&w, &["sync"]);
        landings.push(landing);
    }
    let status = lab.quiet(&w, &["status"]);
    let dirs = lab.quiet(&w, &["dirs", "--status"]);
    assert_eq!(dirs["dirs"][0]["reverted"], status["reverted"]);
    let ids = status["reverted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["landing"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, landings.iter().rev().take(20).collect::<Vec<_>>());
    assert!(!lab.text(&w, &["status"]).contains("已撤回"));
    assert!(lab.text(&w, &["dirs", "--status"]).contains("基线"));
}

/// V08, V09 (CLI), V32: reverted list ordered by newest revert commit first,
/// `status` text prints the list and `--all-reverted` shows every entry,
/// `dir_has_landed` is absent, and `caught_up_step_list` carries named fields.
#[test]
fn v08_v09_v32_reverted_order_all_reverted_text_and_named_steps() {
    let lab = Lab::new("reverted-order-all");
    let w = lab.connect("author");
    let peer = lab.connect("peer");

    // Land L0 first, then L1..L20 (land + revert each), then revert L0 last.
    lab.write(&w, "old.txt", "l0\n");
    let l0 = lab.quiet(&w, &["land", "-m", "L0-oldest"])["entry"]["candidate"]
        .as_str()
        .unwrap()
        .to_owned();
    lab.quiet(&w, &["sync"]);
    for i in 1..=20 {
        lab.write(&w, &format!("f{i}.txt"), &format!("v{i}\n"));
        let li = lab.quiet(&w, &["land", "-m", &format!("L{i}")])["entry"]["candidate"]
            .as_str()
            .unwrap()
            .to_owned();
        lab.quiet(&w, &["revert", &li]);
        lab.quiet(&w, &["sync"]);
    }
    lab.quiet(&w, &["revert", &l0, "-m", "latest-revert-of-l0"]);
    lab.quiet(&w, &["sync"]);

    // Peer lands one commit so `w` gets a caught_up_step_list entry too.
    lab.quiet(&peer, &["sync"]);
    lab.write(&peer, "p.txt", "peer\n");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);

    let st = lab.quiet(&w, &["status", "--no-plugins"]);
    assert_eq!(st["reverted_total"], 21, "{st}");
    assert_eq!(st["reverted"].as_array().unwrap().len(), 20);
    assert_eq!(
        st["reverted"][0]["landing"], l0,
        "newest revert must be first"
    );
    assert!(
        st.get("dir_has_landed").is_none(),
        "dir_has_landed must be removed"
    );
    let step_list = st["caught_up_step_list"].as_array().unwrap();
    assert!(!step_list.is_empty(), "{st}");
    assert!(step_list[0]["base"].is_string() && step_list[0]["after_tree"].is_string());

    let txt = lab.text(&w, &["status", "--no-plugins"]);
    assert!(txt.contains("L0-oldest"), "{txt}");
    assert!(
        txt.contains("另有 1 次，用 aigit status --all-reverted 看全部"),
        "{txt}"
    );

    let all = lab.quiet(&w, &["status", "--no-plugins", "--all-reverted"]);
    assert_eq!(all["reverted"].as_array().unwrap().len(), 21);
}

/// V25: `aigit status` after `git reset` clears stale `caught_up_steps` in memory
/// only and does not rewrite `aigit-work.json` on disk.
#[test]
fn v25_readonly_status_after_git_reset_does_not_write_work_json() {
    let lab = Lab::new("v25-status-ro");
    let w = lab.connect("author");
    let peer = lab.connect("peer");
    lab.write(&peer, "p.txt", "peer\n");
    lab.quiet(&peer, &["land"]);
    lab.quiet(&lab.repo(), &["queue", "run"]);
    lab.no_follow();
    let gitdir = std::path::PathBuf::from(lab.git(&w, &["rev-parse", "--absolute-git-dir"]));
    let work_json = gitdir.join("aigit-work.json");
    let before = std::fs::read(&work_json).unwrap();
    assert!(String::from_utf8_lossy(&before).contains("caught_up_steps"));
    lab.git(&w, &["reset", "--hard", "HEAD~1"]);
    lab.quiet(&w, &["status", "--no-plugins"]);
    let after = std::fs::read(&work_json).unwrap();
    assert_eq!(
        before, after,
        "read-only status must not rewrite aigit-work.json"
    );
}
