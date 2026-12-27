use super::*;

#[test]
fn prune_stale_temps_removes_expired_tmp_only() {
    let root = std::env::temp_dir().join(format!("aigit-agent-tmp-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    let old_tmp = root.join("abc.1234.0.tmp");
    let keep_json = root.join("abc.json");
    let keep_lock = root.join("abc.lock");
    fs::write(&old_tmp, b"partial").unwrap();
    fs::write(&keep_json, b"{}").unwrap();
    fs::write(&keep_lock, b"").unwrap();

    prune_stale_temps(&root, Duration::from_secs(3600));
    assert!(old_tmp.exists());

    prune_stale_temps(&root, Duration::ZERO);
    assert!(!old_tmp.exists());
    assert!(keep_json.exists());
    assert!(keep_lock.exists());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pause_propagates_save_error_instead_of_swallowing() {
    let root = std::env::temp_dir().join(format!("aigit-agent-pause-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let data = root.join("data");
    fs::create_dir_all(&data).unwrap();
    let dir = "/tmp/demo-pause";
    let locked = lock(&data, dir).unwrap();
    // Replace target state file path with a non-empty directory so rename fails.
    fs::create_dir_all(locked.path().join("blocker")).unwrap();
    let res = locked.pause(&data, || {});
    assert!(res.is_err(), "pause must propagate save failure");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn read_path_rejects_non_current_format_and_corrupt_files() {
    let root = std::env::temp_dir().join(format!("aigit-agent-read-path-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();

    assert!(matches!(
        read_path(&root.join("missing.json"), None).unwrap(),
        ReadResult::Missing
    ));

    let current = root.join("current.json");
    fs::write(&current, format!(r#"{{"format":{FORMAT},"dir":"/wt"}}"#)).unwrap();
    assert!(matches!(
        read_path(&current, Some("/wt")).unwrap(),
        ReadResult::Ok(st) if st.dir == "/wt"
    ));
    assert!(matches!(
        read_path(&current, Some("/other")).unwrap(),
        ReadResult::Corrupt { .. }
    ));

    for (name, body, want_fmt) in [
        (
            "fmt3.json",
            r#"{"format":3,"dir":"/wt","session":"s1"}"#,
            3u64,
        ),
        ("fmt8.json", r#"{"format":8,"dir":"/wt","session":{}}"#, 8),
        ("fmt9.json", r#"{"format":9,"dir":"/wt","inbox":{}}"#, 9),
        (
            "fmt10.json",
            r#"{"format":10,"dir":"/wt","repo":{"recorded":"abc"}}"#,
            10,
        ),
    ] {
        let p = root.join(name);
        fs::write(&p, body).unwrap();
        assert!(
            matches!(
                read_path(&p, Some("/wt")).unwrap(),
                ReadResult::UnsupportedFormat { format: Some(format), dir: Some(ref d), .. }
                    if format == want_fmt && d == "/wt"
            ),
            "expected UnsupportedFormat({want_fmt}) for {name}"
        );
    }

    let missing_peer = root.join("missing_peer.json");
    fs::write(
        &missing_peer,
        format!(
            r#"{{"format":{FORMAT},"dir":"/wt","inbox":{{"notes":[{{"key":"peer:abc","from":"aigit-agent","todo":false,"paths":["f.txt"],"text":"old"}}]}}}}"#
        ),
    )
    .unwrap();
    assert!(matches!(
        read_path(&missing_peer, Some("/wt")).unwrap(),
        ReadResult::Corrupt { .. }
    ));

    let future_fmt = root.join("future.json");
    fs::write(
        &future_fmt,
        format!(r#"{{"format":{},"dir":"/wt"}}"#, FORMAT + 1),
    )
    .unwrap();
    assert!(matches!(
        read_path(&future_fmt, None).unwrap(),
        ReadResult::UnsupportedFormat { format: Some(format), .. } if format == u64::from(FORMAT + 1)
    ));

    let empty_obj = root.join("empty.json");
    fs::write(&empty_obj, "{}").unwrap();
    assert!(matches!(
        read_path(&empty_obj, None).unwrap(),
        ReadResult::UnsupportedFormat { format: None, .. }
    ));

    let bad_json = root.join("bad.json");
    fs::write(&bad_json, "{broken").unwrap();
    assert!(matches!(
        read_path(&bad_json, None).unwrap(),
        ReadResult::Corrupt { .. }
    ));

    let truncated_json = root.join("truncated.json");
    fs::write(&truncated_json, r#"{"format":9,"dir":"#).unwrap();
    assert!(matches!(
        read_path(&truncated_json, None).unwrap(),
        ReadResult::Corrupt { .. }
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn lock_rejects_unsupported_format_and_preserves_state_and_sidecars() {
    let root = std::env::temp_dir().join(format!(
        "aigit-agent-lock-unsupported-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    let data = root.join("data");
    let dir = "/tmp/demo-unsupported";
    let path = state_path(&data, dir);
    let sidecar = seen_store::sidecar_path(&path);
    let log = looklog::log_path_for_state(&path).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::create_dir_all(log.parent().unwrap()).unwrap();

    for (field, expected) in [
        (r#""format":9,"#.to_owned(), "9".to_owned()),
        (r#""format":10,"#.to_owned(), "10".to_owned()),
        (r#""format":11,"#.to_owned(), "11".to_owned()),
        (
            format!(r#""format":{},"#, FORMAT + 1),
            (FORMAT + 1).to_string(),
        ),
        (String::new(), "格式号缺失或无效".to_owned()),
        (
            r#""format":"11","#.to_owned(),
            "格式号缺失或无效".to_owned(),
        ),
    ] {
        let state_bytes =
            format!(r#"{{{field}"dir":"{dir}","inbox":{{"reverted_seen":["reverted:l1"]}}}}"#)
                .into_bytes();
        let sidecar_bytes = br#"{"session":"s1","heads":["abc"]}"#.to_vec();
        let log_bytes = b"#session 1 s1\nf.txt\n".to_vec();
        fs::write(&path, &state_bytes).unwrap();
        fs::write(&sidecar, &sidecar_bytes).unwrap();
        fs::write(&log, &log_bytes).unwrap();

        let err_light = lock_light(&data, dir)
            .err()
            .expect("lock_light must reject unsupported format");
        assert!(err_light.contains(&expected), "{err_light}");
        assert!(err_light.contains(&FORMAT.to_string()), "{err_light}");
        assert!(err_light.contains("已保留原文件"), "{err_light}");

        let err_full = lock(&data, dir)
            .err()
            .expect("lock must reject unsupported format");
        assert_eq!(err_full, err_light);

        assert_eq!(fs::read(&path).unwrap(), state_bytes);
        assert_eq!(fs::read(&sidecar).unwrap(), sidecar_bytes);
        assert_eq!(fs::read(&log).unwrap(), log_bytes);
    }

    let _ = fs::remove_dir_all(&root);
}
