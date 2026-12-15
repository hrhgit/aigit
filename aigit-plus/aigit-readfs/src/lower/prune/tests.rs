use super::auto::{
    AutoDecision, BASE_COOLDOWN_SECS, CooldownStamp, decide_auto, in_cooldown, next_cooldown_stamp,
    quick_needs_prune, read_cooldown, record_cooldown, stamp_in_cooldown,
};
use super::refs::parse_packed_ref;
use super::*;
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_store(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aigit-readfs-prune-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_durations_and_never_and_rejects_bad_ones() {
    assert_eq!(parse_duration("now").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("0").unwrap(), Duration::ZERO);
    assert_eq!(parse_duration("45").unwrap(), Duration::from_secs(45));
    assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
    assert_eq!(parse_duration("24h").unwrap(), Duration::from_secs(86_400));
    assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
    assert_eq!(
        parse_duration("2w").unwrap(),
        Duration::from_secs(14 * 86_400)
    );
    assert_eq!(parse_expire("never").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_expire("NEVER").unwrap(), EXPIRE_NEVER);
    assert_eq!(parse_duration("abc").unwrap_err().code, "usage");
    assert_eq!(parse_duration("-1h").unwrap_err().code, "usage");
    assert_eq!(parse_expire("abc").unwrap_err().code, "usage");
}

#[test]
fn parses_packed_refs_and_peeled_tags() {
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha2 = "fedcba9876543210fedcba9876543210fedcba98";
    let sample = format!(
        "# pack-refs with: peeled fully-peeled sorted\n\
         {sha1} refs/heads/main\n\
         {sha1} refs/aigit/main\n\
         ^{sha2}\n"
    );
    assert_eq!(
        parse_packed_ref(&sample, "refs/aigit/main").as_deref(),
        Some(sha2)
    );
    let plain = format!("{sha1} refs/aigit/main\n");
    assert_eq!(
        parse_packed_ref(&plain, "refs/aigit/main").as_deref(),
        Some(sha1)
    );
    assert_eq!(parse_packed_ref(&plain, "refs/aigit/other"), None);
}

#[test]
fn auto_decision_always_runs_for_orphans_and_backoffs_unexpired_overflow() {
    assert_eq!(decide_auto(0, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 0, 1, 32), AutoDecision::Run);
    assert_eq!(decide_auto(40, 0, 0, 32), AutoDecision::Backoff);
    assert_eq!(decide_auto(40, 33, 0, 32), AutoDecision::Run);
    assert_eq!(decide_auto(10, 10, 0, 32), AutoDecision::Skip);
}

#[test]
fn quick_needs_prune_triggers_on_orphans_or_threshold_overflow_without_stat() {
    let store = temp_store("quick-peek");
    assert!(!quick_needs_prune(&store, 2).unwrap());

    std::fs::create_dir_all(store.join("notes")).unwrap();
    std::fs::create_dir_all(store.join(".locks")).unwrap();
    assert!(!quick_needs_prune(&store, 2).unwrap());

    for i in 0..2 {
        std::fs::create_dir_all(store.join(format!("{i:040x}"))).unwrap();
    }
    assert!(!quick_needs_prune(&store, 2).unwrap());

    let orphan = store.join(".tmp-orphan");
    std::fs::create_dir_all(&orphan).unwrap();
    assert!(quick_needs_prune(&store, 2).unwrap());
    std::fs::remove_dir_all(&orphan).unwrap();
    assert!(!quick_needs_prune(&store, 2).unwrap());

    std::fs::create_dir_all(store.join(format!("{:040x}", 2))).unwrap();
    assert!(quick_needs_prune(&store, 2).unwrap());

    let _ = std::fs::remove_dir_all(&store);
    assert!(!quick_needs_prune(&store, 2).unwrap());
}

#[test]
fn cooldown_handles_bounds_clock_skew_and_backoff_progression() {
    let stamp = Some(CooldownStamp {
        at: 1000,
        cooldown_secs: 300,
    });
    assert!(stamp_in_cooldown(stamp, 1000));
    assert!(stamp_in_cooldown(stamp, 1299));
    assert!(!stamp_in_cooldown(stamp, 1300));
    assert!(!stamp_in_cooldown(stamp, 999));

    assert_eq!(
        next_cooldown_stamp(stamp, false, 2000).cooldown_secs,
        BASE_COOLDOWN_SECS * 2
    );
    assert_eq!(
        next_cooldown_stamp(stamp, true, 2000).cooldown_secs,
        BASE_COOLDOWN_SECS
    );

    let store = temp_store("cooldown-io");
    assert!(!in_cooldown(&store));
    record_cooldown(&store, false);
    assert!(in_cooldown(&store));
    assert_eq!(
        read_cooldown(&store).unwrap().cooldown_secs,
        BASE_COOLDOWN_SECS
    );
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(read_cooldown(&store).unwrap().at <= now_secs);
    record_cooldown(&store, false);
    assert_eq!(
        read_cooldown(&store).unwrap().cooldown_secs,
        BASE_COOLDOWN_SECS * 2
    );
    record_cooldown(&store, true);
    assert_eq!(
        read_cooldown(&store).unwrap().cooldown_secs,
        BASE_COOLDOWN_SECS
    );
    let _ = std::fs::remove_dir_all(&store);
}

#[test]
fn is_recent_short_circuits_on_dir_mtime_and_falls_back_to_lock_mtime() {
    let store = temp_store("is-recent");
    let dir = store.join(format!("{:040x}", 1));
    let lock = entry_lock_path(&store, &format!("{:040x}", 1));
    std::fs::create_dir_all(&dir).unwrap();
    let now = SystemTime::now();
    let one_hour = Duration::from_secs(3600);

    assert!(is_recent(&dir, &lock, false, now, one_hour).unwrap());
    assert!(is_recent(&dir, &lock, false, now, EXPIRE_NEVER).unwrap());
    assert!(!is_recent(&dir, &lock, false, now, Duration::ZERO).unwrap());

    let old = now - Duration::from_secs(48 * 3600);
    std::fs::File::open(&dir)
        .unwrap()
        .set_modified(old)
        .unwrap();
    assert!(!is_recent(&dir, &lock, false, now, one_hour).unwrap());

    std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
    std::fs::write(&lock, b"").unwrap();
    assert!(is_recent(&dir, &lock, false, now, one_hour).unwrap());
    assert!(!is_recent(&dir, &lock, true, now, one_hour).unwrap());

    let _ = std::fs::remove_dir_all(&store);
}
