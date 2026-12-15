use super::*;
use std::sync::Barrier;

fn temp_lock_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "aigit-locks-{tag}-{}-{}",
        std::process::id(),
        NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn guard_registers_exports_blocks_reentry_and_clears_on_drop() {
    let dir = temp_lock_dir("unit");
    let lock_path = dir.join("sample.lock");

    let guard = LockGuard::take(&lock_path).unwrap();
    let exported = export_env().expect("exported while held");
    let parsed = parse_live(&exported).unwrap();
    let norm = normalize(&lock_path);
    assert!(
        parsed
            .iter()
            .any(|(pid, p)| *pid == std::process::id() && same_path(p, &norm)),
        "missing held lock in {exported}"
    );

    let err = LockGuard::take(&lock_path).err().expect("re-entry");
    assert_eq!(err.code, "nested");
    assert!(err.message.contains("sample.lock"), "{}", err.message);
    assert!(
        err.message.contains(&std::process::id().to_string()),
        "{}",
        err.message
    );
    let timeout_err = LockGuard::take_timeout(&lock_path, Duration::from_secs(5))
        .err()
        .expect("same-chain take_timeout must fail fast");
    assert_eq!(timeout_err.code, "nested");
    assert!(LockGuard::try_take(&lock_path).unwrap().is_none());

    drop(guard);
    assert!(check_not_held(&lock_path).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn private_locks_belong_to_one_callback_and_still_detect_reentry() {
    let dir = temp_lock_dir("private");
    let path = dir.join("first.lock");
    let a = LockGuard::try_take_private(&path).unwrap().unwrap();
    let b = LockGuard::try_take_private(&dir.join("second.lock"))
        .unwrap()
        .unwrap();
    assert_eq!(check_not_held(&path).unwrap_err().code, "nested");
    let contains = |env: Option<String>| {
        parse_live(&env.unwrap_or_default())
            .unwrap()
            .into_iter()
            .any(|(_, p)| same_path(&p, &normalize(&path)))
    };
    assert!(contains(a.child_env()));
    assert!(!contains(b.child_env()));
    assert!(!contains(export_env()));
    drop((a, b));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn sibling_take_timeout_waits_or_times_out_instead_of_nested() {
    let dir = temp_lock_dir("sibling-timeout");
    let lock_path = dir.join("shared.lock");
    let (held, release) = (Barrier::new(2), Barrier::new(2));
    std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            let guard = LockGuard::take(&lock_path).unwrap();
            held.wait();
            release.wait();
            drop(guard);
        });
        let h2 = s.spawn(|| {
            held.wait();
            assert!(
                LockGuard::take_timeout(&lock_path, Duration::from_millis(20))
                    .unwrap()
                    .is_none()
            );
            release.wait();
            let acquired = LockGuard::take_timeout(&lock_path, Duration::from_secs(2))
                .unwrap()
                .expect("must acquire after sibling releases");
            drop(acquired);
        });
        h1.join().unwrap();
        h2.join().unwrap();
    });
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_live_filters_dead_pids_and_rejects_corrupt_context() {
    assert!(parse_live("").unwrap().is_empty());
    assert!(parse_live("   ").unwrap().is_empty());
    let raw = json!([
        {"pid": std::process::id(), "path": "/tmp/a.lock"},
        {"pid": 0, "path": "/tmp/zero.lock"},
        {"pid": 999_999_999u32, "path": "/tmp/dead.lock"},
    ])
    .to_string();
    let live = parse_live(&raw).unwrap();
    assert_eq!(live.len(), 1, "{live:?}");
    assert_eq!(live[0].0, std::process::id());
    for bad in ["not-json", "{}", "[{\"pid\":1}]", "[{\"path\":\"/tmp/x\"}]"] {
        assert!(parse_live(bad).is_err(), "must reject corrupt `{bad}`");
    }
}
