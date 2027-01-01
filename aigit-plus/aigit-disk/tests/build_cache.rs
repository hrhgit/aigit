//! The multi-language cache is inside the common Git directory, beside aigit/.
use crate::common::{Lab, TAG_LINE, set_tree_age};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn publish(path: &Path, lock: &str, cost_ns: u64, hits: u64) {
    fs::create_dir_all(path).unwrap();
    let tag = json!({"version": 1, "lock": lock, "cost_ns": cost_ns, "hits": hits});
    fs::write(path.join("CACHEDIR.TAG"), format!("{TAG_LINE}{tag}\n")).unwrap();
    fs::write(path.join("checksum"), format!("{}\n", "a".repeat(64))).unwrap();
    fs::write(path.join("program"), vec![1; 256 * 1024]).unwrap();
}

fn entry(lab: &Lab, language: &str, cost_ns: u64, hits: u64) -> PathBuf {
    let path = lab
        .repo()
        .join(".git/aigit-build-cache/v1")
        .join(language)
        .join("a".repeat(64));
    publish(&path, "self", cost_ns, hits);
    fs::write(path.with_extension("lock"), []).unwrap();
    path
}

#[test]
fn budget_keeps_an_old_expensive_build_and_honors_reuse() {
    let lab = Lab::new("build-cost");
    lab.config_set("aigit-disk.minFree", "0%");
    let old = entry(&lab, "rustc-bin", 300, 0);
    let cheap = entry(&lab, "go-link", 20, 0);
    let frequent = entry(&lab, "future", 10, 4);
    set_tree_age(&old, 30000);
    set_tree_age(&cheap, 10000);
    set_tree_age(&frequent, 20000);
    let du = lab.disk(&["du", "--json"]).json;
    let used = du["project"]["bytes"].as_u64().unwrap();
    assert_eq!(du["build"]["caches"].as_array().unwrap().len(), 3);
    assert!(
        du["build"]["caches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["hits"] == 4 && m["cost_ns"] == 10)
    );
    lab.config_set(
        "aigit-disk.maxProjectSize",
        &(used - 128 * 1024).to_string(),
    );
    for args in [["clean", "-n", "--json"].as_slice(), &["clean", "--json"]] {
        let result = lab.disk(args).json;
        assert_eq!(result["cleaned"].as_array().unwrap().len(), 1, "{result}");
        assert_eq!(result["cleaned"][0]["path"], json!(cheap));
        assert_eq!(result["tight"], false);
        assert_eq!(cheap.exists(), args.contains(&"-n"));
    }
    assert!(old.exists() && frequent.exists() && cheap.with_extension("lock").exists());
}

#[test]
fn repeated_rebuilds_change_the_next_choice_but_preview_does_not() {
    let lab = Lab::new("rebuilds");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.idle", "0");
    lab.config_set("aigit-disk.maxSize", "400k");
    let expensive = entry(&lab, "rustc-bin", 50, 0);
    for pass in 0..3 {
        let cheap = entry(&lab, "go-link", 10, 0);
        let expect = if pass < 2 { &cheap } else { &expensive };
        for args in [["clean", "-n", "--json"].as_slice(), &["clean", "--json"]] {
            let result = lab.disk(args).json;
            assert_eq!(result["cleaned"][0]["path"], json!(expect), "{result}");
            assert_eq!(result["cleaned"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn link_benefits_from_the_cost_of_its_source_records() {
    let lab = Lab::new("build-alias");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.idle", "0");
    lab.config_set("aigit-disk.maxSize", "400k");
    let group = lab
        .repo()
        .join(".git/aigit-build-cache/v1/rust")
        .join("b".repeat(64));
    let link = group.join("links").join("a".repeat(64));
    publish(&link, "group", 1, 0);
    fs::write(group.with_extension("lock"), []).unwrap();
    let alias = group.join("c".repeat(64));
    fs::create_dir(&alias).unwrap();
    let tag = json!({"version": 1, "lock": "group", "cost_ns": 100, "hits": 2});
    fs::write(alias.join("CACHEDIR.TAG"), format!("{TAG_LINE}{tag}\n")).unwrap();
    fs::write(
        alias.join("record.json"),
        json!({"digest": {}, "shared": "a".repeat(64)}).to_string(),
    )
    .unwrap();
    let alternative = entry(&lab, "go-link", 10, 0);
    let report = lab.disk(&["clean", "--json"]).json;
    assert_eq!(report["cleaned"][0]["path"], json!(alternative));
    assert!(link.is_dir() && alias.is_dir());
}

#[test]
fn addition_after_review_preserves_the_whole_build() {
    let lab = Lab::new("build-late-write");
    let path = entry(&lab, "go-link", 40, 0);
    let (out, ()) = crate::sweep_race_guards::paused_at(
        &lab,
        &["clean", "--now", "--json"],
        "after_review_verify",
        || fs::write(path.join("notes"), "keep").unwrap(),
    );
    assert_eq!(out.json["kept"][0]["reason"], "changed", "{}", out.out);
    assert!(path.join("notes").exists() && path.join("program").exists());
}

#[test]
fn shared_lock_covers_a_rust_group_and_its_links() {
    let lab = Lab::new("build-group-lock");
    let group = lab
        .repo()
        .join(".git/aigit-build-cache/v1/rust")
        .join("b".repeat(64));
    let program = group.join("links").join("a".repeat(64));
    let record = group.join("c".repeat(64));
    publish(&program, "group", 90, 1);
    publish(&record, "group", 100, 1);
    fs::remove_file(record.join("checksum")).unwrap();
    fs::remove_file(record.join("program")).unwrap();
    let link = json!({"digest":{}, "shared":"a".repeat(64)});
    fs::write(record.join("record.json"), link.to_string()).unwrap();
    let lock = fs::File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .open(group.with_extension("lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    for args in [
        ["clean", "--now", "--json"].as_slice(),
        &["clean", "--now", "-n", "--json"],
    ] {
        let result = lab.disk(args).json;
        assert_eq!(result["kept"].as_array().unwrap().len(), 2, "{result}");
        assert!(
            result["kept"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["reason"] == "build_busy")
        );
    }
    assert!(program.exists() && record.exists());
    drop(lock);
    let result = lab.disk(&["clean", "--now", "--json"]).json;
    assert_eq!(result["cleaned"].as_array().unwrap().len(), 2, "{result}");
    assert!(!program.exists() && !record.exists());
    assert!(group.with_extension("lock").is_file());
}

#[test]
fn unknown_and_mixed_build_directories_are_preserved() {
    let lab = Lab::new("build-unproven");
    let unmarked = entry(&lab, "one", 4, 0);
    let other = entry(&lab, "two", 5, 0);
    let mixed = entry(&lab, "three", 6, 0);
    let unlocked = entry(&lab, "four", 7, 0);
    fs::remove_file(unmarked.join("CACHEDIR.TAG")).unwrap();
    fs::write(
        other.join("CACHEDIR.TAG"),
        format!("{TAG_LINE}{{\"version\":2}}\n"),
    )
    .unwrap();
    fs::write(mixed.join("notes"), "written by hand").unwrap();
    fs::remove_file(unlocked.with_extension("lock")).unwrap();
    let result = lab.disk(&["clean", "--now", "--json"]).json;
    assert_eq!(result["cleaned"].as_array().unwrap().len(), 0, "{result}");
    for path in [unmarked, other, mixed, unlocked] {
        assert!(path.join("program").exists());
    }
}
