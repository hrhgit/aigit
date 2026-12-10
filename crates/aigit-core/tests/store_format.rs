//! Data directory format (`meta.format = "2"`) refusal tests for `Store::open`
//! and `Store::init`, verifying old/unknown/missing formats are rejected
//! without modifying `state.db`.
mod common;

use aigit_core::git::MAIN;
use aigit_core::store::Store;
use common::Repo;
use rusqlite::Connection;
use std::fs;
use std::path::Path;

// Transitional format-1 hint: remove together with `store/upgrade.rs` once
// `/srv/aigit` has switched to format 2 and one stable release has been cut afterward.
const FORMAT_1_MSG: &str = "这个中心是旧格式（1），这一版 aigit 只认格式 2。用 aigit init --upgrade 升级；先看要做什么加 --dry-run。";

fn make_raw_db(common: &Path, sql: &str) -> std::path::PathBuf {
    let dir = common.join("aigit");
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("state.db");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    db_path
}

fn db_tables(db_path: &Path) -> Vec<String> {
    let db = Connection::open(db_path).unwrap();
    let mut stmt = db
        .prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn user_version(db_path: &Path) -> i64 {
    let db = Connection::open(db_path).unwrap();
    db.query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap()
}

fn format_value(common: &Path) -> Option<String> {
    let db = Connection::open(common.join("aigit/state.db")).unwrap();
    db.query_row("SELECT value FROM meta WHERE key='format'", [], |r| {
        r.get(0)
    })
    .ok()
}

#[test]
fn init_writes_format_2_and_reinit_succeeds() {
    let repo = Repo::new("format2-init");
    let _ = repo.commit("base");
    let common = repo.dir().join(".git");

    let store = Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("2"));
    drop(store);

    let opened = Store::open(&common).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("2"));
    drop(opened);

    let reinit = Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("2"));
    drop(reinit);
}

#[test]
fn format_1_db_is_refused_by_open_and_init_without_modifying_db() {
    let repo = Repo::new("format1-refuse");
    let _ = repo.commit("base");
    let common = repo.dir().join(".git");
    let db_path = make_raw_db(
        &common,
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
         INSERT INTO meta(key, value) VALUES('format', '1');",
    );
    let before = fs::read(&db_path).unwrap();

    let open_err = Store::open(&common)
        .err()
        .expect("open must refuse format 1");
    assert_eq!(open_err.code, "format");
    assert_eq!(open_err.message, FORMAT_1_MSG);
    assert_eq!(
        fs::read(&db_path).unwrap(),
        before,
        "open must not modify db"
    );
    assert!(!common.join("aigit/state.db-wal").exists());
    assert!(!common.join("aigit/state.db-shm").exists());

    let init_err = Store::init(&common, &repo.dir(), Some("main"))
        .err()
        .expect("init must refuse format 1");
    assert_eq!(init_err.code, "format");
    assert_eq!(init_err.message, FORMAT_1_MSG);
    assert_eq!(
        fs::read(&db_path).unwrap(),
        before,
        "init must not modify db"
    );
    assert!(!common.join("aigit/state.db-wal").exists());
    assert!(!common.join("aigit/state.db-shm").exists());
    assert_eq!(db_tables(&db_path), vec!["meta"]);
    assert_eq!(user_version(&db_path), 0);
    assert!(
        aigit_core::Git::new(&common)
            .ref_commit(MAIN)
            .unwrap()
            .is_none(),
        "refused init must not create refs/aigit/main"
    );
}

#[test]
fn missing_format_row_is_refused_by_open_and_init_without_modifying_db() {
    let repo = Repo::new("format-missing-refuse");
    let _ = repo.commit("base");
    let common = repo.dir().join(".git");
    let db_path = make_raw_db(
        &common,
        "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);",
    );
    let before = fs::read(&db_path).unwrap();

    let open_err = Store::open(&common)
        .err()
        .expect("open must refuse missing format");
    assert_eq!(open_err.code, "format");
    assert_eq!(open_err.message, "数据目录的格式是 无，这个程序只认 2。");
    assert_eq!(
        fs::read(&db_path).unwrap(),
        before,
        "open must not modify db"
    );

    let init_err = Store::init(&common, &repo.dir(), Some("main"))
        .err()
        .expect("init must refuse missing format");
    assert_eq!(init_err.code, "format");
    assert_eq!(init_err.message, "数据目录的格式是 无，这个程序只认 2。");
    assert_eq!(
        fs::read(&db_path).unwrap(),
        before,
        "init must not modify db"
    );
    assert_eq!(db_tables(&db_path), vec!["meta"]);
    assert_eq!(user_version(&db_path), 0);
}

#[test]
fn unknown_format_value_is_refused_by_open_and_init_without_modifying_db() {
    for (val, expected_msg) in [
        ("3", "数据目录的格式是 3，这个程序只认 2。"),
        ("", "数据目录的格式是 空，这个程序只认 2。"),
    ] {
        let repo = Repo::new(&format!("format-other-{val}"));
        let _ = repo.commit("base");
        let common = repo.dir().join(".git");
        let db_path = make_raw_db(
            &common,
            &format!(
                "CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO meta(key, value) VALUES('format', '{val}');"
            ),
        );
        let before = fs::read(&db_path).unwrap();

        let open_err = Store::open(&common).err().expect("open must refuse");
        assert_eq!(open_err.code, "format");
        assert_eq!(open_err.message, expected_msg);
        assert_eq!(fs::read(&db_path).unwrap(), before);

        let init_err = Store::init(&common, &repo.dir(), Some("main"))
            .err()
            .expect("init must refuse");
        assert_eq!(init_err.code, "format");
        assert_eq!(init_err.message, expected_msg);
        assert_eq!(fs::read(&db_path).unwrap(), before);
    }
}

#[test]
fn empty_state_db_finishes_init_while_non_empty_without_meta_is_refused() {
    let repo_empty = Repo::new("format-empty-db");
    let _ = repo_empty.commit("base");
    let common_empty = repo_empty.dir().join(".git");
    fs::create_dir_all(common_empty.join("aigit")).unwrap();
    fs::write(common_empty.join("aigit/state.db"), b"").unwrap();
    let store = Store::init(&common_empty, &repo_empty.dir(), Some("main")).unwrap();
    assert_eq!(format_value(&common_empty).as_deref(), Some("2"));
    drop(store);

    let repo_other = Repo::new("format-no-meta-table");
    let _ = repo_other.commit("base");
    let common_other = repo_other.dir().join(".git");
    let db_path = make_raw_db(&common_other, "CREATE TABLE other(id INTEGER PRIMARY KEY);");
    let before = fs::read(&db_path).unwrap();
    let err = Store::init(&common_other, &repo_other.dir(), Some("main"))
        .err()
        .expect("init must refuse non-empty db without meta table");
    assert_eq!(err.code, "format");
    assert_eq!(err.message, "数据目录的格式是 无，这个程序只认 2。");
    assert_eq!(fs::read(&db_path).unwrap(), before);
}
