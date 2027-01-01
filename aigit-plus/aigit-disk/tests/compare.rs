use crate::common::*;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};

fn compare(lab: &Lab) -> Value {
    let out = lab.disk(&["compare", "--json"]);
    assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    let data = out.json;
    assert_eq!(data["ok"], true, "{data}");
    for key in ["plan", "bytes", "center_bytes"] {
        assert_eq!(data["full"][key], data["incremental"][key], "{key}");
    }
    for key in ["cpu_us", "wall_us"] {
        let sum: u64 = [&data["load"], &data["save"], &data["incremental"]["cost"]]
            .iter()
            .map(|v| v[key].as_u64().unwrap())
            .sum();
        assert_eq!(data["incremental_total"][key], sum);
    }
    data
}

#[test]
fn compare_is_independent_of_cleanup_and_observes_real_changes() {
    let lab = Lab::new("compare");
    let repo = lab.repo();
    let state = lab.data_dir().join("disk");
    let book = state.join("compare.json");
    lab.config_set("aigit-disk.maxProjectSize", "1k");
    lab.config_set("aigit-disk.idle", "0");
    let disposable = make_tagged_cache(&repo, "target", 3600, 8192);
    let private = make_tagged_cache(&repo, "build", 3600, 4096);
    lab.write(&repo, ".aigit/files/private", "build/debug/artifact.bin\n");
    lab.write(&repo, "src/a", "small");
    let first = compare(&lab);
    assert_eq!(first["generation"], 1);
    assert_eq!(first["full_first"], true);
    assert_eq!(first["incremental"]["reused"], 0);
    let plan = first["full"]["plan"].as_array().unwrap();
    assert!(plan.iter().any(|c| c["private_example"] == "build/debug/artifact.bin" && c["reason"] == "private"), "{plan:?}");
    assert!(plan.iter().any(|c| c["verdict"] == "clean"), "{plan:?}");
    assert_eq!(
        fs::metadata(&book).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let before = fs::read(&book).unwrap();
    for args in [&["du", "--json"][..], &["clean", "-n", "--json"]] {
        let run = lab.disk(args);
        assert_eq!(run.code, 0, "{} {}", run.out, run.err);
        assert_eq!(fs::read(&book).unwrap(), before);
    }
    fs::write(repo.join("src/a"), vec![7; 131072]).unwrap();
    let grown = compare(&lab);
    assert_eq!(grown["generation"], 2);
    assert_eq!(grown["full_first"], false);
    assert!(grown["full"]["bytes"].as_u64() > first["full"]["bytes"].as_u64());
    fs::hard_link(repo.join("src/a"), disposable.join("second")).unwrap();
    compare(&lab);
    fs::rename(repo.join("src"), repo.join("dst")).unwrap();
    symlink(&lab.root, repo.join("src")).unwrap();
    compare(&lab);
    assert!(private.is_dir() && disposable.is_dir());
    for name in [
        "state.json",
        "build-budget.json",
        "sweep.log",
        "sweeping",
        "pending",
    ] {
        assert!(!state.join(name).exists(), "{name}");
    }
}

#[test]
fn refuse_unreadable_books_and_concurrent_writers_without_replacing_the_book() {
    let lab = Lab::new("compare-book");
    let state = lab.data_dir().join("disk");
    let path = state.join("compare.json");
    compare(&lab);
    let previous = fs::read(&path).unwrap();
    let lock = aigit_plugin_kit::fsutil::try_lock_exclusive_checked(&state.join("compare.lock"))
        .unwrap()
        .unwrap();
    assert_ne!(lab.disk(&["compare", "--json"]).code, 0);
    assert_eq!(fs::read(&path).unwrap(), previous);
    drop(lock);
    let mut book: Value = serde_json::from_slice(&previous).unwrap();
    book["version"] = json!(999);
    for invalid in [serde_json::to_vec(&book).unwrap(), b"{".to_vec()] {
        fs::write(&path, &invalid).unwrap();
        assert_ne!(lab.disk(&["compare", "--rebuild", "--json"]).code, 0);
        assert_eq!(fs::read(&path).unwrap(), invalid);
    }
    fs::write(&path, previous).unwrap();
    let interrupted = state.join("compare.json.123.0.tmp");
    fs::write(&interrupted, b"{").unwrap();
    let r = lab.disk(&["compare", "--rebuild", "--json"]);
    assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    assert_eq!(r.json["generation"], 2);
    assert_eq!(r.json["incremental"]["reused"], 0);
    assert_eq!(fs::read(interrupted).unwrap(), b"{");
}

#[test]
fn reject_link_in_place_of_book() {
    let lab = Lab::new("compare-link");
    let path = lab.data_dir().join("disk/compare.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let external = lab.root.join("external");
    fs::write(&external, "untouched").unwrap();
    symlink(&external, &path).unwrap();
    assert_ne!(lab.disk(&["compare", "--json"]).code, 0);
    assert_eq!(fs::read_to_string(&external).unwrap(), "untouched");
    assert!(path.is_symlink());
}
