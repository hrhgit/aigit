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
    let path = lab.repo().join(".git/aigit-build-cache/v1").join(language).join("a".repeat(64));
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
    lab.config_set("aigit-disk.maxProjectSize", &(used - 128 * 1024).to_string());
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
fn shared_lock_covers_a_rust_group_and_its_links() {
    let lab = Lab::new("build-group-lock");
    let group = lab.repo().join(".git/aigit-build-cache/v1/rust").join("b".repeat(64));
    let program = group.join("links").join("a".repeat(64));
    let record = group.join("c".repeat(64));
    publish(&program, "group", 90, 1);
    publish(&record, "group", 100, 1);
    fs::remove_file(record.join("checksum")).unwrap();
    fs::remove_file(record.join("program")).unwrap();
    let link = json!({"digest":{}, "shared":"a".repeat(64)});
    fs::write(record.join("record.json"), link.to_string()).unwrap();
    let lock = fs::File::create(group.with_extension("lock")).unwrap();
    lock.lock_shared().unwrap();
    for args in [["clean", "--now", "--json"].as_slice(), &["clean", "--now", "-n", "--json"]] {
        let result = lab.disk(args).json;
        assert_eq!(result["kept"].as_array().unwrap().len(), 2, "{result}");
        assert!(result["kept"].as_array().unwrap().iter().all(|v| v["reason"] == "build_busy"));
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
    fs::write(other.join("CACHEDIR.TAG"), format!("{TAG_LINE}{{\"version\":2}}\n")).unwrap();
    fs::write(mixed.join("notes"), "written by hand").unwrap();
    fs::remove_file(unlocked.with_extension("lock")).unwrap();
    let result = lab.disk(&["clean", "--now", "--json"]).json;
    assert_eq!(result["cleaned"].as_array().unwrap().len(), 0, "{result}");
    for path in [unmarked, other, mixed, unlocked] {
        assert!(path.join("program").exists());
    }
}
