//! AIGITDB2 initialization and format refusal preserve the repository data.

use crate::common::Repo;
use aigit_core::Git;
use aigit_core::git::MAIN;
use aigit_core::store::Store;
use std::fs;

const MAGIC: &[u8; 8] = b"AIGITDB2";
const HEADER_BYTES: usize = 4096;

#[test]
fn init_writes_native_header_and_reinit_succeeds() {
    let repo = Repo::new("native-format-init");
    let base = repo.commit("base");
    let common = repo.dir().join(".git");
    Store::init(&common, &repo.dir(), Some("main")).unwrap();
    let bytes = fs::read(common.join("aigit/state.db")).unwrap();
    assert!(bytes.starts_with(MAGIC));
    Store::open(&common).unwrap();
    Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert_eq!(repo.git(&["rev-parse", MAIN]), base);
}

fn assert_refused_without_modification(name: &str, before: &[u8]) {
    let repo = Repo::new(name);
    repo.commit("base");
    let common = repo.dir().join(".git");
    let dir = common.join("aigit");
    let config = common.join("config");
    let config_before = fs::read(&config).unwrap();
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    fs::write(&path, before).unwrap();

    let check = |result: aigit_core::Result<Store>| {
        assert_eq!(result.err().expect("must reject the file").code, "format");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        assert_eq!(fs::read(&config).unwrap(), config_before);
        assert!(Git::new(&common).ref_commit(MAIN).unwrap().is_none());
    };
    check(Store::open(&common));
    check(Store::init(&common, &repo.dir(), Some("main")));
}

#[test]
fn sqlite_file_is_refused_without_modification() {
    // Use a full page so rejection exercises the format check, not the length check.
    let header = b"SQLite format 3\0";
    let mut bytes = [0; HEADER_BYTES];
    bytes[..header.len()].copy_from_slice(header);
    assert_refused_without_modification("native-format-sqlite", &bytes);
}

#[test]
fn unknown_native_format_is_refused_without_modification() {
    let mut bytes = [0; HEADER_BYTES];
    bytes[..MAGIC.len()].copy_from_slice(b"AIGITDB1");
    assert_refused_without_modification("native-format-previous", &bytes);
    bytes[..MAGIC.len()].copy_from_slice(b"AIGITDB3");
    assert_refused_without_modification("native-format-future", &bytes);
}

#[test]
fn confirmed_frame_damage_is_a_database_error_and_preserves_the_file() {
    let repo = Repo::new("native-damaged");
    repo.commit("base");
    let common = repo.dir().join(".git");
    drop(Store::init(&common, &repo.dir(), Some("main")).unwrap());
    let path = common.join("aigit/state.db");
    let db = aigit_store::Database::open(&path, false).unwrap();
    db.write(aigit_store::Durability::Sync, |tx| -> std::io::Result<()> {
        tx.put(b"payload".to_vec(), b"original-payload".to_vec());
        tx.next_event();
        Ok(())
    })
    .unwrap();
    drop(db);
    drop(Store::open(&common).unwrap());
    let mut damaged = fs::read(&path).unwrap();
    let at = damaged
        .windows(16)
        .position(|v| v == b"original-payload")
        .unwrap();
    damaged[at] ^= 1;
    fs::write(&path, &damaged).unwrap();
    for result in [
        Store::open(&common),
        Store::init(&common, &repo.dir(), Some("main")),
    ] {
        let error = result.err().expect("must reject damaged payload");
        assert_eq!(error.code, "db");
        assert!(error.message.contains("state.db"), "{error}");
        assert!(error.message.contains("字节"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), damaged);
    }
}

#[test]
fn truncated_native_file_is_refused_without_modification() {
    assert_refused_without_modification("native-format-truncated", MAGIC);
}

#[test]
fn init_finishes_an_empty_file_left_by_an_interrupted_init() {
    let repo = Repo::new("native-format-empty");
    let base = repo.commit("base");
    let common = repo.dir().join(".git");
    let dir = common.join("aigit");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("state.db");
    fs::write(&path, []).unwrap();

    let error = Store::open(&common).err().expect("open requires a header");
    assert_eq!(error.code, "format");
    assert!(fs::read(&path).unwrap().is_empty());

    Store::init(&common, &repo.dir(), Some("main")).unwrap();
    assert!(fs::read(&path).unwrap().starts_with(MAGIC));
    Store::open(&common).unwrap();
    assert_eq!(repo.git(&["rev-parse", MAIN]), base);
}
