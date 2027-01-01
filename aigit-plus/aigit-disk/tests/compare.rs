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

fn read_json(path: &std::path::Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn real_sweeps_publish_private_usage_and_previews_only_borrow_it() {
    let lab = Lab::new("usage");
    lab.config_set("aigit-disk.minFree", "0%");
    let state = lab.data_dir().join("disk");
    let path = state.join("usage.json");
    let repo = lab.repo();
    lab.write(&repo, "src/x", "small");
    assert_eq!(lab.sweep().code, 0);
    assert!(!path.exists());
    lab.config_set("aigit-disk.maxProjectSize", "4G");
    let preview = [&["du", "--json"][..], &["clean", "-n", "--json"]];
    for args in preview {
        assert_eq!(lab.disk(args).code, 0);
        assert!(!path.exists());
    }
    assert_eq!(lab.sweep().code, 0);
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let old = fs::read(&path).unwrap();
    let book = read_json(&path);
    assert_eq!(book["generation"], 1);
    for args in preview {
        let out = lab.disk(args);
        assert_eq!(out.code, 0, "{}", out.err);
        let scan = &out.json["project"]["scan"];
        assert_eq!(scan["generation"], 1, "{}", out.out);
        assert_eq!(scan["published"], false);
        assert_eq!(fs::read(&path).unwrap(), old);
    }
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.code, 0, "{} {}", clean.out, clean.err);
    assert_eq!(clean.json["project"]["scan"]["generation"], 2);
    assert_eq!(clean.json["project"]["scan"]["published"], true);
    assert_eq!(read_json(&path)["generation"], 2);
    assert!(!state.join("compare.json").exists());
}

#[test]
fn wrong_old_charges_cannot_grant_credit_or_remove_a_cache() {
    let lab = Lab::new("usage-amount");
    let repo = lab.repo();
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.maxProjectSize", "8M");
    let cache = make_tagged_cache(&repo, "target", 20000, 512 * 1024);
    let state = lab.data_dir().join("disk");
    let path = state.join("usage.json");
    lab.write(&repo, "src/x", "small");
    let src = fs::canonicalize(repo.join("src")).unwrap();
    let key = src.to_str().unwrap();
    assert_eq!(lab.sweep().code, 0);
    let mut book = read_json(&path);
    let charge = book["rows"][key]["unique"].as_u64().unwrap();
    book["rows"][key]["unique"] = json!(100 * 1024 * 1024);
    fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
    assert_eq!(lab.sweep().code, 0);
    assert!(cache.is_dir());
    assert_eq!(read_json(&path)["rows"][key]["unique"], charge);
    fs::write(src.join("x"), vec![9; 10 * 1024 * 1024]).unwrap();
    assert_eq!(lab.sweep().code, 0);
    assert!(!cache.exists());
    assert!(src.join("x").is_file());
    assert_eq!(read_json(&state.join("build-budget.json"))["remaining"], 0);
    let log = fs::read_to_string(state.join("sweep.log")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["scan"]["generation"], 3);
    assert_eq!(last["scan"]["published"], true);
}

#[test]
fn unsupported_or_linked_usage_is_preserved_and_never_counts_as_a_sample() {
    let lab = Lab::new("usage-invalid");
    lab.config_set("aigit-disk.maxProjectSize", "4G");
    let path = lab.data_dir().join("disk/usage.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let outside = lab.root.join("outside");
    fs::write(&outside, b"untouched").unwrap();
    symlink(&outside, &path).unwrap();
    let check = || {
        let out = lab.disk(&["clean", "--json"]);
        assert_eq!(out.code, 0, "{}", out.err);
        let scan = &out.json["project"]["scan"];
        assert_eq!(scan["published"], false);
        assert!(scan["error"].is_string());
        assert_eq!(scan["reused"], 0);
    };
    check();
    assert_eq!(fs::read(&outside).unwrap(), b"untouched");
    assert!(path.is_symlink());
    fs::remove_file(&path).unwrap();
    let valid = br#"{"version":1,"generation":2,"roots":{},"rows":{}}"#;
    fs::write(&outside, valid).unwrap();
    fs::hard_link(&outside, &path).unwrap();
    check();
    assert_eq!(fs::read(&outside).unwrap(), valid);
    assert_eq!(fs::read(&path).unwrap(), valid);
    fs::remove_file(&path).unwrap();
    for bad in [
        r#"{"version":999,"generation":1,"roots":{},"rows":{}}"#,
        "{",
    ] {
        fs::write(&path, bad).unwrap();
        check();
        assert_eq!(fs::read_to_string(&path).unwrap(), bad);
    }
}

#[test]
fn published_worktree_changes_drive_normal_accounting_without_compare() {
    let lab = Lab::new("usage-event");
    lab.config_set("aigit-disk.maxProjectSize", "4G");
    lab.config_set("aigit-disk.minFree", "0%");
    lab.config_set("aigit-disk.interval", "0");
    lab.install();
    let wt = lab.connect("usage-wt");
    let state = lab.data_dir().join("disk");
    let src = wt.join("src");
    let mut generation = 0;
    for size in [96, 16384] {
        lab.write_bytes(&wt, "src/file", &vec![1; size]);
        lab.aigit(&wt, &["publish"]);
        lab.deliver();
        let actual =
            aigit_plugin_kit::platform::file_disk_info(&fs::metadata(src.join("file")).unwrap())
                .disk_bytes;
        let key = fs::canonicalize(&src).unwrap().to_str().unwrap().to_owned();
        aigit_test_kit::wait_for_ok("event sweep published the new measurement", || {
            let log = fs::read_to_string(state.join("sweep.log")).unwrap_or_default();
            let Some(item) = log
                .lines()
                .last()
                .and_then(|l| serde_json::from_str::<Value>(l).ok())
            else {
                return Err(json!(log));
            };
            if item["scan"]["generation"].as_u64().unwrap_or(0) <= generation
                || state.join("sweeping").exists()
                || state.join("pending").exists()
            {
                return Err(item);
            }
            assert!(matches!(
                item["trigger"].as_str(),
                Some("event" | "pending")
            ));
            assert_eq!(item["status"], "done");
            assert_eq!(item["scan"]["published"], true);
            let book = read_json(&state.join("usage.json"));
            assert_eq!(book["rows"][&key]["unique"], actual);
            assert_eq!(book["generation"], item["scan"]["generation"]);
            Ok(())
        });
        generation = read_json(&state.join("usage.json"))["generation"]
            .as_u64()
            .unwrap();
    }
    assert!(!state.join("compare.json").exists());
}
