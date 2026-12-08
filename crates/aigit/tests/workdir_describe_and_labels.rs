//! Workdir `--title` / `--label` handling across external close (review #17)
//! and clearing labels on `WorkDir::forget()` (review #23).
mod common;

use common::{Lab, landed};
use serde_json::json;

// #23: 改动落地关闭（阻塞 land、`#30` catch_up、`aigit close`）后，旧标签必须清空，
// 不能泄漏到同目录的下一个新改动。
#[test]
fn forget_clears_labels_across_land_catch_up_and_close() {
    // Case A: blocking `land`.
    let lab = Lab::new("labels-after-land");
    let w1 = lab.connect("w1");
    lab.set_line(&w1, "f.txt", 2, "two");
    lab.ok(&w1, &["publish", "--label", "env=prod", "--label", "a=1"]);
    assert!(landed(&lab.ok(&w1, &["land"])));
    lab.settle();

    lab.write(&w1, "g.txt", "next change\n");
    let pub2 = lab.ok(&w1, &["publish"]);
    let c2 = pub2["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown = lab.ok(&lab.repo(), &["show", &c2]);
    assert_eq!(
        shown["version"]["labels"],
        json!({}),
        "labels from previous landed change must not leak into next change: {shown}"
    );

    // Case B: `#30` auto-close via `catch_up`.
    lab.set_line(&w1, "f.txt", 3, "three");
    lab.ok(&w1, &["publish", "--label", "tier=canary"]);
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.ok(&lab.repo(), &["queue", "run"]);

    lab.write(&w1, "h.txt", "after catchup\n");
    let pub3 = lab.ok(&w1, &["publish"]);
    let c3 = pub3["status"]["change"]["id"].as_str().unwrap().to_string();
    let shown3 = lab.ok(&lab.repo(), &["show", &c3]);
    assert_eq!(
        shown3["version"]["labels"],
        json!({}),
        "labels after catch_up auto-close must not leak: {shown3}"
    );
}

// #17 + #23: 改动被外部关闭后，本次 `publish`/`sync` 显式传入的 `--title` 和 `--label`
// 必须应用到新开的改动上，而旧改动遗留的标题和标签必须被清除。
#[test]
fn explicit_title_and_labels_survive_externally_closed_change() {
    let lab = Lab::new("title-after-ext-close");
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // 1. `publish` after external close with new edits.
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
    assert_eq!(
        p2["status"]["change"]["title"], "fresh-title",
        "explicit --title must not be wiped by forget(): {p2}"
    );
    assert_eq!(
        p2["status"]["version"]["labels"],
        json!({"fresh": "2"}),
        "old labels must be cleared while new --label survives: {p2}"
    );

    // 2. `publish` after external close WITHOUT new file edits (CenterState::Closed path).
    lab.ok(&repo, &["close", &c2]);
    let p3 = lab.ok(
        &w1,
        &["publish", "--title", "fresh-no-edit", "--label", "k=v"],
    );
    let c3 = p3["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c3, c2);
    assert_eq!(
        p3["status"]["change"]["title"], "fresh-no-edit",
        "explicit --title on unchanged files after external close must survive: {p3}"
    );
    assert_eq!(p3["status"]["version"]["labels"], json!({"k": "v"}), "{p3}");

    // 3. `sync` after external close (adopt path).
    lab.ok(&repo, &["close", &c3]);
    let s4 = lab.ok(
        &w1,
        &["sync", "--title", "fresh-sync", "--label", "mode=sync"],
    );
    let c4 = s4["status"]["change"]["id"].as_str().unwrap().to_string();
    assert_ne!(c4, c3);
    assert_eq!(
        s4["status"]["change"]["title"], "fresh-sync",
        "explicit --title on sync after external close must survive: {s4}"
    );
    assert_eq!(
        s4["status"]["version"]["labels"],
        json!({"mode": "sync"}),
        "{s4}"
    );
}
