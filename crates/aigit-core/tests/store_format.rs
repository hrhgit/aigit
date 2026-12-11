//! Data directory format (`meta.format = "3"`) refusal tests for `Store::open`
//! and `Store::init`, verifying old/unknown/missing formats are rejected
//! without modifying `state.db`.
mod common;

use aigit_core::git::MAIN;
use aigit_core::store::Store;
use common::Repo;
use rusqlite::Connection;
use std::fs;
use std::path::Path;

// Transitional format-1 hint: remove together with `store/upgrade/mod.rs` once
// `/srv/aigit` has switched to format 3 and one stable release has been cut afterward.
const FORMAT_1_MSG: &str = "这个中心是旧格式（1），这一版 aigit 只认格式 3。用 aigit init --upgrade 升级；先看要做什么加 --dry-run。";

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
fn init_writes_format_3_and_reinit_succeeds() {
    let repo = Repo::new("format2-init");
    let _ = repo.commit("base");
    let common = repo.dir().join(".git");

    let store = Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("3"));
    drop(store);

    let opened = Store::open(&common).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("3"));
    drop(opened);

    let reinit = Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert_eq!(format_value(&common).as_deref(), Some("3"));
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
    assert_eq!(open_err.message, "数据目录的格式是 无，这个程序只认 3。");
    assert_eq!(
        fs::read(&db_path).unwrap(),
        before,
        "open must not modify db"
    );

    let init_err = Store::init(&common, &repo.dir(), Some("main"))
        .err()
        .expect("init must refuse missing format");
    assert_eq!(init_err.code, "format");
    assert_eq!(init_err.message, "数据目录的格式是 无，这个程序只认 3。");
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
        ("4", "数据目录的格式是 4，这个程序只认 3。".to_string()),
        ("", "数据目录的格式是 空，这个程序只认 3。".to_string()),
        ("2", FORMAT_1_MSG.replace("（1）", "（2）")),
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
    assert_eq!(format_value(&common_empty).as_deref(), Some("3"));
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
    assert_eq!(
        err.message,
        "数据目录缺少 meta 表，不是这个程序能认的格式 3。"
    );
    assert_eq!(fs::read(&db_path).unwrap(), before);
}

#[test]
fn open_without_meta_table_returns_format_without_modifying_db() {
    // 1. Non-empty SQLite DB missing `meta` table -> `Store::open` / `Store::open_with` report `format`.
    let repo_other = Repo::new("format-open-no-meta");
    let _ = repo_other.commit("base");
    let common_other = repo_other.dir().join(".git");
    let db_path = make_raw_db(&common_other, "CREATE TABLE other(id INTEGER PRIMARY KEY);");
    let before = fs::read(&db_path).unwrap();

    let open_err = Store::open(&common_other)
        .err()
        .expect("open must refuse db without meta table");
    assert_eq!(open_err.code, "format", "got: {open_err:?}");
    assert!(
        open_err.message.contains("meta") || open_err.message.contains("格式"),
        "unexpected message: {}",
        open_err.message
    );
    assert_eq!(fs::read(&db_path).unwrap(), before);
    assert!(!common_other.join("aigit/state.db-wal").exists());
    assert!(!common_other.join("aigit/state.db-shm").exists());

    // 2. Empty 0-byte `state.db` -> `Store::open_with` also reports `format` (not `db`) and leaves file empty.
    let repo_empty = Repo::new("format-open-empty-db");
    let _ = repo_empty.commit("base");
    let common_empty = repo_empty.dir().join(".git");
    fs::create_dir_all(common_empty.join("aigit")).unwrap();
    let empty_path = common_empty.join("aigit/state.db");
    fs::write(&empty_path, b"").unwrap();

    let empty_err = Store::open_with(aigit_core::Git::new(&common_empty))
        .err()
        .expect("open_with must refuse empty db without meta table");
    assert_eq!(empty_err.code, "format", "got: {empty_err:?}");
    assert!(
        empty_err.message.contains("meta") || empty_err.message.contains("格式"),
        "unexpected message: {}",
        empty_err.message
    );
    assert_eq!(fs::read(&empty_path).unwrap(), b"");
    assert!(!common_empty.join("aigit/state.db-wal").exists());

    // 3. Truly corrupt non-SQLite file still reports `db`, not `format`.
    let repo_bad = Repo::new("format-open-corrupt-db");
    let _ = repo_bad.commit("base");
    let common_bad = repo_bad.dir().join(".git");
    fs::create_dir_all(common_bad.join("aigit")).unwrap();
    fs::write(
        common_bad.join("aigit/state.db"),
        b"not a sqlite database\n",
    )
    .unwrap();
    let bad_err = Store::open(&common_bad)
        .err()
        .expect("open must fail on corrupt file");
    assert_eq!(bad_err.code, "db", "got: {bad_err:?}");
}
