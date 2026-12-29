use super::{build_round, prepare_bin};
use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

#[test]
fn overlapping_requests_share_only_the_current_preparation() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("debug/tool");
    let release = dir.path().join("release/tool");
    let other = dir.path().join("debug/other");
    let calls = AtomicUsize::new(0);

    // 先让所有调用加入本轮，再交给线程执行，避免靠调度快慢制造重叠。
    let rounds: Vec<_> = (0..8).map(|_| build_round(&exe, "app")).collect();
    let current = &rounds[0];
    for (path, package) in [(&release, "app"), (&other, "app"), (&exe, "other")] {
        assert!(!Arc::ptr_eq(current, &build_round(path, package)));
    }
    std::thread::scope(|scope| {
        let calls = &calls;
        for round in &rounds {
            scope.spawn(move || {
                round.get_or_init(|| {
                    calls.fetch_add(1, Ordering::SeqCst);
                });
            });
        }
    });
    assert_eq!(calls.into_inner(), 1);
    // 即使上一轮还有调用方没返回，新请求也必须重新看文件。
    assert!(!Arc::ptr_eq(current, &build_round(&exe, "app")));
}

#[test]
fn failed_preparation_retries_and_success_does_not_hide_changes_or_force() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("aigit");
    let waiting = build_round(&exe, "aigit");
    let failed = std::panic::catch_unwind(|| {
        prepare_bin(&exe, "aigit", false, || panic!("build failed"));
    });
    assert!(failed.is_err());
    assert!(waiting.get().is_none());

    prepare_bin(&exe, "aigit", false, || fs::write(&exe, "retry").unwrap());
    assert!(waiting.get().is_some());
    assert_eq!(fs::read(&exe).unwrap(), b"retry");
    fs::File::options()
        .write(true)
        .open(&exe)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH)
        .unwrap();
    prepare_bin(&exe, "aigit", false, || fs::write(&exe, "rebuilt").unwrap());
    assert_eq!(fs::read(&exe).unwrap(), b"rebuilt");
    let pending = build_round(&exe, "aigit");
    prepare_bin(&exe, "aigit", true, || fs::write(&exe, "forced").unwrap());
    assert!(pending.get().is_none());
    assert_eq!(fs::read(&exe).unwrap(), b"forced");
    fs::remove_file(&exe).unwrap();
    prepare_bin(&exe, "aigit", false, || fs::write(&exe, "missing").unwrap());
    assert_eq!(fs::read(&exe).unwrap(), b"missing");
}
