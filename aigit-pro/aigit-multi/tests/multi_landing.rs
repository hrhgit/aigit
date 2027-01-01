//! Replay Multi.Reopen on two centers, a bare remote and the Go versions provider.
use crate::common::{Cluster, Machine};
use aigit_plugin_kit::git::trailers;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Undo {
    After,
    Before,
    Late,
}

#[derive(Debug, Deserialize)]
struct Schedule {
    count: usize,
    knows_first: bool,
    expire: bool,
    merge: bool,
    undo: Undo,
    at_sync: String,
    after: String,
}

fn change(machine: &Machine, id: &str) -> Value {
    let report = machine.request(&json!({"op":"changes", "ids":[id], "with":["landings"]}));
    let row = &report["changes"][0];
    assert_eq!(row["id"], id);
    row.clone()
}

fn state(row: &Value) -> &str {
    match row["state"].as_str().unwrap() {
        "open" => "open",
        "closed" => row["close_reason"].as_str().unwrap(),
        other => panic!("{other}: {row}"),
    }
}

struct Start {
    work: PathBuf,
    id: String,
    manual: String,
}

fn prepare(c: &Cluster) -> Start {
    let (owner, peer) = (&c.machines[0], &c.machines[1]);
    owner.install_origin();
    peer.install_origin();
    let work = owner.connect("wa");
    owner.write(&work, "feature.txt", "draft\n");
    let id = owner.publish_id(&work);
    let other = owner.connect("other");
    owner.write(&other, "manual.txt", "never landed\n");
    let manual = owner.publish_id(&other);
    owner.run_once_ok();
    peer.run_once_ok();
    assert_eq!(state(&change(peer, &id)), "open");
    assert_eq!(state(&change(peer, &manual)), "open");
    Start { work, id, manual }
}

fn land_versions(c: &Cluster, start: &Start, case: &Schedule) -> Vec<String> {
    let (owner, peer) = (&c.machines[0], &c.machines[1]);
    let mut versions = Vec::new();
    for content in ["first\n", "first\nsecond\n"].into_iter().take(case.count) {
        owner.write(&start.work, "feature.txt", content);
        let p = owner.publish(&start.work);
        assert_eq!(p["status"]["change"]["id"], start.id);
        let version = p["status"]["version"]["commit"].clone();
        if versions.is_empty() && case.knows_first {
            owner.run_once_ok();
            peer.run_once_ok();
            assert_eq!(change(peer, &start.id)["latest"]["commit"], version);
        }
        versions.push(version);
    }
    if case.merge {
        let wb = peer.connect("wb");
        peer.write(&wb, "independent.txt", "parallel\n");
        peer.land(&wb);
        peer.run_once_ok();
    }
    let mut commits = Vec::new();
    for version in versions {
        owner.request(&json!({"op":"enqueue", "change":start.id, "version":version}));
        owner.run_queue();
        let commit = owner.main_commit();
        let msg = owner
            .inner
            .git(owner.repo(), &["show", "-s", "--format=%B", &commit]);
        assert_eq!(trailers(&msg, "Aigit-Version"), [version.as_str().unwrap()]);
        commits.push(commit);
    }
    assert_eq!(commits.len(), case.count);
    owner.request(&json!({"op":"close", "change":start.id, "reason":"landed"}));
    owner.request(&json!({"op":"close", "change":start.manual, "reason":"closed"}));
    commits
}

fn revert(m: &Machine, target: &str) {
    m.request(&json!({"op":"enqueue", "revert":target}));
    m.run_queue();
    let body = m
        .inner
        .git(m.repo(), &["show", "-s", "--format=%B", "refs/aigit/main"]);
    assert_eq!(trailers(&body, "Aigit-Revert"), [target]);
}

fn replay(c: &Cluster, start: &Start, case: Schedule) {
    let (owner, peer) = (&c.machines[0], &c.machines[1]);
    let commits = land_versions(c, start, &case);
    let last = commits.last().unwrap();
    if case.undo == Undo::Before {
        revert(owner, last);
    }
    let local = owner.main_commit();
    owner.run_once_ok();
    let shared = c.remote_refs()["refs/heads/main"].clone();
    if case.merge {
        let side = owner
            .inner
            .git(owner.repo(), &["rev-parse", &format!("{shared}^2")]);
        assert_eq!(side, local);
    } else {
        assert_eq!(shared, local);
    }
    if case.expire {
        owner.config("aigit-multi.keepDays", "0");
        owner.run_once_ok();
    }
    let sheet = c.remote_manifest_json(&owner.machine_id());
    assert!(sheet["changes"].get(&start.id).is_none(), "{sheet}");
    for commit in &commits {
        assert_eq!(
            sheet["landed"].get(commit).is_none(),
            case.expire,
            "{sheet}"
        );
    }
    if case.undo == Undo::Late {
        // Pull the commits before resuming drafts. The sheet still names the
        // tip before the receiver's revert, not the receiver's current tip.
        peer.config("aigit-multi.drafts", "off");
        peer.run_once_ok();
        assert_eq!(peer.main_commit(), shared);
        revert(peer, last);
        peer.config("aigit-multi.drafts", "v1:versions");
    }
    peer.run_once_ok();
    let at_sync = change(peer, &start.id);
    let lost_first = case.count == 1 && case.undo != Undo::After;
    assert_eq!(
        at_sync["landing_count"],
        usize::from(case.knows_first && !lost_first)
    );
    if case.undo == Undo::After {
        revert(peer, last);
    }
    let spec = "refs/aigit/main:feature.txt";
    if case.count == 2 {
        assert_eq!(peer.inner.git(peer.repo(), &["show", spec]), "first");
    } else {
        assert_ne!(
            peer.inner
                .git_try(peer.repo(), &["cat-file", "-e", spec])
                .code,
            0
        );
    }
    let after = change(peer, &start.id);
    assert_eq!(state(&after), case.after, "{case:?}: {at_sync} -> {after}");
    assert_eq!(state(&at_sync), case.at_sync, "{case:?}: {at_sync}");
    assert_eq!(state(&change(peer, &start.manual)), "closed");
    if case.merge {
        assert_eq!(
            peer.inner
                .git(peer.repo(), &["show", "refs/aigit/main:independent.txt"]),
            "parallel"
        );
    }
    if case.undo == Undo::Late {
        // Once the owner has seen the revert, the receiver can close again.
        owner.run_once_ok();
        assert_eq!(owner.main_commit(), peer.main_commit());
        peer.run_once_ok();
        let expected = if case.count > 1 || !case.expire {
            "landed"
        } else {
            "closed"
        };
        assert_eq!(state(&change(peer, &start.id)), expected);
    }
}

#[test]
fn expired_drafts_and_reverts_agree_with_git() {
    let traces: Vec<Schedule> =
        serde_json::from_str(include_str!("../../../formal/multi-landing-golden.json")).unwrap();
    Cluster::replay_cases("reopen", &["alpha", "beta"], traces, prepare, replay);
}
