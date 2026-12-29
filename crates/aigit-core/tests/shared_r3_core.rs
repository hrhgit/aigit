//! Round-3 kernel landing-record regression tests (`R-01`..`R-13`, `R-22`,
//! `R-24`, `R-33`, `R-34`, `R-44`).

use crate::common::{Repo, meta_value, min_trunk_step, set_meta};
use aigit_core::git::MAIN;
use aigit_core::request;
use aigit_core::store::Store;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;

fn req(store: &Store, mut body: Value) -> Value {
    body["protocol"] = json!(2);
    request::handle(store, &body).unwrap_or_else(|e| panic!("request {body} failed: {e:?}"))
}

fn req_err(store: &Store, mut body: Value) -> aigit_core::Error {
    body["protocol"] = json!(2);
    request::handle(store, &body).expect_err(&format!("expected error for {body}"))
}

fn events_of(store: &Store, kind: &str) -> Vec<Value> {
    let evs = req(store, json!({"op": "events", "since": 0, "limit": 1000}));
    evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == kind)
        .cloned()
        .collect()
}

fn all_events(store: &Store) -> Vec<Value> {
    req(store, json!({"op": "events", "since": 0, "limit": 1000}))["events"]
        .as_array()
        .unwrap()
        .clone()
}

fn commit_file(repo: &Repo, parent: &str, path: &str, content: &str, msg: &str) -> String {
    repo.git(&["checkout", "-q", "-f", "--detach", parent]);
    let full = repo.dir().join(path);
    if let Some(p) = full.parent() {
        fs::create_dir_all(p).unwrap();
    }
    fs::write(&full, content).unwrap();
    repo.git(&["add", path]);
    let tree = repo.git(&["write-tree"]);
    repo.git(&["commit-tree", &tree, "-p", parent, "-m", msg])
}

fn commit_tree_parents(repo: &Repo, tree: &str, parents: &[&str], msg: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for p in parents {
        args.extend(["-p", *p]);
    }
    args.extend(["-m", msg]);
    repo.git(&args)
}

fn make_version(
    _store: &Store,
    repo: &Repo,
    base: &str,
    ch: &str,
    file: &str,
    body: &str,
) -> String {
    commit_file(
        repo,
        base,
        file,
        body,
        &format!("ver {file}\n\nAigit-Change: {ch}\n"),
    )
}

fn init_store(name: &str) -> (Repo, Store, String) {
    let repo = Repo::new(name);
    let base = repo.commit("base");
    let store = Store::init(&repo.dir().join(".git"), &repo.dir(), Some("main")).unwrap();
    (repo, store, base)
}

#[path = "shared_r3_core/golden.rs"]
mod golden;
#[path = "shared_r3_core/integrity.rs"]
mod integrity;
#[path = "shared_r3_core/reconcile.rs"]
mod reconcile;
#[path = "shared_r3_core/single.rs"]
mod single;
