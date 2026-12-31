//! Main-ref exactness, odd HEAD refusal, `dir_connected` events, and
//! refusal of unsupported center formats.
use super::*;

// 主干就是叫这个名字的那个引用：git 会顺着猜到的同名标签不算，分支名只当名字用，
// 放在它位置上的符号引用拒绝，它指着的分支不会被处理程序挪动。
#[test]
fn main_is_the_ref_of_exactly_that_name() {
    let lab = Lab::new("exact");
    let repo = lab.repo();
    let start = lab.main();
    lab.git(&repo, &["commit", "-q", "--allow-empty", "-m", "later"]);
    let later = lab.branch_main();
    let no_main = || {
        lab.git_code(&repo, &["rev-parse", "--verify", "-q", MAIN])
            .0
            != 0
    };

    // A tag that git finds under the name of main is not main: with main
    // gone, it starts from the branch, not from where the tag is.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["tag", MAIN, &start]);
    let guess = format!("{MAIN}^{{commit}}");
    assert_eq!(lab.git(&repo, &["rev-parse", &guess]), start, "git's guess");
    lab.quiet(&repo, &["ls"]);
    assert_eq!(
        lab.git(&repo, &["for-each-ref", "--format=%(objectname)", MAIN]),
        later
    );
    lab.git(&repo, &["tag", "-d", MAIN]);

    // The branch it starts from is a name, not something to work out.
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["config", "aigit.main", "main~1"]);
    let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.json["error"], "no_main", "{} {}", r.out, r.err);
    assert!(no_main());
    lab.git(&repo, &["config", "aigit.main", "main"]);
    lab.quiet(&repo, &["ls"]);
    assert_eq!(lab.main(), later);

    // A symbolic ref put in its place. Nothing is read through it, and the
    // runner does not move the branch it points at. Keep background runners
    // off (`AIGIT_NO_RUNNER=1`) while staging the symbolic ref (Rule 1).
    lab.hook("cat > /dev/null; exit 0");
    let w = lab.root.join("w1");
    lab.quiet(&repo, &["connect", w.to_str().unwrap()]);
    lab.set_line(&w, "f.txt", 2, "two");
    let entry = lab.quiet(&w, &["land", "--no-wait"])["entry"].clone();
    lab.git(&repo, &["update-ref", "-d", MAIN]);
    lab.git(&repo, &["symbolic-ref", MAIN, "refs/heads/main"]);
    let r = lab.run(&repo, &["ls"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_eq!(r.code, 1, "{} {}", r.out, r.err);
    assert_eq!(r.json["error"], "bad_ref", "{} {}", r.out, r.err);
    let qr = lab.run(&repo, &["queue", "run"], &[("AIGIT_NO_RUNNER", "1")], None);
    assert_ne!(qr.code, 0, "{} {}", qr.out, qr.err);
    assert_eq!(qr.json["error"], "bad_ref", "{} {}", qr.out, qr.err);
    assert_eq!(lab.branch_main(), later, "the branch was not moved");
    assert_eq!(lab.status(&repo), "");
    assert_eq!(lab.line(&repo, "f.txt", 2), "2");
    lab.git(&repo, &["symbolic-ref", "--delete", MAIN]);
    lab.git(&repo, &["update-ref", MAIN, &later]);
    let e = lab.entry(entry["entry"].as_i64().unwrap());
    assert_eq!(e["state"], "queued", "{e}");
    assert_eq!(lab.main(), later);
}

// 有人把目录的 HEAD 挂到了主干那个引用上（它不是分支）：明说，不在上面干活，主干不动。
#[test]
fn a_head_put_on_main_itself_is_refused() {
    let lab = Lab::new("odd-head");
    let repo = lab.repo();
    let main = lab.main();
    lab.git(&repo, &["symbolic-ref", "HEAD", MAIN]);
    lab.write(&repo, "g.txt", "edited\n");
    for cmd in [&["status"][..], &["sync"], &["land"], &["abandon"]] {
        let r = lab.run(&repo, cmd, &[], None);
        assert_eq!(r.code, 1, "{cmd:?}: {} {}", r.out, r.err);
        assert_eq!(r.json["error"], "odd_head", "{cmd:?}: {}", r.out);
    }
    assert_eq!(lab.main(), main, "main did not move");
    assert_eq!(lab.read(&repo, "g.txt"), "edited\n");

    // Back on a branch, it works as before.
    lab.git(&repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
    assert!(landed(&lab.ok(&repo, &["land"])));
    assert_eq!(lab.on_main("g.txt"), "edited");
    assert_eq!(lab.branch_main(), lab.main());
}

// `aigit connect` 建好工作目录后发一次 `dir_connected`（change 为 null，带 dir、branch、machine）；
// 失败的 connect 不发事件；事件也会交给登记在 `aigit.onEvent` 里的插件。
#[test]
fn connect_emits_dir_connected_event_with_fields() {
    let lab = Lab::new("dir-connected");
    let repo = lab.repo();
    let machine = lab.request(serde_json::json!({"op": "main"})).json["machine"]
        .as_str()
        .expect("center machine id")
        .to_string();

    // 1. 默认名字的新目录。
    let w1 = lab.root.join("alpha");
    let r1 = lab.ok(&repo, &["connect", w1.to_str().unwrap()]);
    let p1 = r1["path"].as_str().unwrap().to_string();
    assert!(Path::new(&p1).is_absolute(), "dir must be absolute: {p1}");

    // 2. 用 `--name` 另起名字的新目录。
    let w2 = lab.root.join("beta-dir");
    let r2 = lab.ok(
        &repo,
        &["connect", w2.to_str().unwrap(), "--name", "custom"],
    );
    let p2 = r2["path"].as_str().unwrap().to_string();

    // 3. 失败的 connect（保留名或非工作树已有路径）不发 dir_connected；
    //    已接上的目录重跑 connect 幂等返回 0 且不再重复发 dir_connected。
    let bad = lab.run(
        &repo,
        &["connect", lab.root.join("main").to_str().unwrap()],
        &[],
        None,
    );
    assert_eq!(bad.code, 1);
    let plain_dir = lab.root.join("plain-not-worktree");
    fs::create_dir_all(&plain_dir).unwrap();
    let bad_existing = lab.run(&repo, &["connect", plain_dir.to_str().unwrap()], &[], None);
    assert_eq!(bad_existing.code, 1, "{}", bad_existing.out);
    assert_eq!(bad_existing.json["error"], "not_a_workdir");
    let exists = lab.run(&repo, &["connect", w1.to_str().unwrap()], &[], None);
    assert_eq!(exists.code, 0, "{}", exists.out);
    assert_eq!(exists.json["already_connected"], true);

    let evs = lab.ok(&repo, &["events", "--kind", "dir_connected"])["events"]
        .as_array()
        .cloned()
        .unwrap();
    assert_eq!(evs.len(), 2, "expected 2 dir_connected events: {evs:?}");

    assert_eq!(evs[0]["kind"], "dir_connected");
    assert!(evs[0]["change"].is_null(), "{}", evs[0]);
    assert_eq!(evs[0]["data"]["dir"], p1);
    assert_eq!(evs[0]["data"]["branch"], "aigit/alpha");
    assert_eq!(evs[0]["data"]["machine"], machine);

    assert_eq!(evs[1]["kind"], "dir_connected");
    assert!(evs[1]["change"].is_null(), "{}", evs[1]);
    assert_eq!(evs[1]["data"]["dir"], p2);
    assert_eq!(evs[1]["data"]["branch"], "aigit/custom");
    assert_eq!(evs[1]["data"]["machine"], machine);

    let ev_text = lab.text(&repo, &["events", "--kind", "dir_connected"]);
    assert!(ev_text.contains("接入工作目录"), "{ev_text}");
    assert!(ev_text.contains("aigit/custom"), "{ev_text}");
}

#[test]
fn unsupported_format_leaves_the_repo_untouched() {
    let lab = Lab::empty("cli-format");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    lab.git(&repo, &["init", "-q", "-b", "main"]);
    lab.write(&repo, "f.txt", "uncommitted\n");
    let data = repo.join(".git/aigit");
    let hook = repo.join(".git/hooks/post-commit");
    let config = repo.join(".git/config");
    fs::create_dir_all(&data).unwrap();
    fs::write(&hook, "user hook\n").unwrap();
    let config_before = fs::read(&config).unwrap();
    let db_path = data.join("state.db");
    let mut sqlite = [0; 4096];
    let sqlite_header = b"SQLite format 3\0";
    sqlite[..sqlite_header.len()].copy_from_slice(sqlite_header);
    let mut future = [0; 4096];
    future[..8].copy_from_slice(b"AIGITDB3");
    let mut previous = [0; 4096];
    previous[..8].copy_from_slice(b"AIGITDB1");
    for (format, before) in [
        ("SQLite", sqlite.as_slice()),
        ("previous Native", previous.as_slice()),
        ("future Native", future.as_slice()),
        ("truncated Native", b"AIGITDB2".as_slice()),
    ] {
        fs::write(&db_path, before).unwrap();
        for args in [
            &["status", "--no-plugins"][..],
            &["init"],
            &["plugin", "run"],
        ] {
            let r = lab.run(&repo, args, &[], None);
            assert_eq!(r.code, 1, "{format} {args:?}: {}", r.out);
            assert_eq!(r.json["error"], "format", "{format} {args:?}: {}", r.out);
            assert_eq!(fs::read(&db_path).unwrap(), before);
            assert_eq!(fs::read_dir(&data).unwrap().count(), 1);
            assert_eq!(fs::read(&config).unwrap(), config_before);
            assert_eq!(fs::read_to_string(&hook).unwrap(), "user hook\n");
            assert_eq!(lab.read(&repo, "f.txt"), "uncommitted\n");
            assert!(lab.git(&repo, &["for-each-ref"]).is_empty());
        }
    }
}

#[test]
fn init_rejects_unknown_options_before_creating_a_repo() {
    let lab = Lab::empty("init-options");
    let repo = lab.repo();
    fs::create_dir_all(&repo).unwrap();
    for arg in ["--upgrade", "--dry-run"] {
        let result = lab.run(&repo, &["init", arg], &[], None);
        assert_ne!(result.code, 0, "{}", result.out);
        assert_eq!(result.json["error"], "usage", "{}", result.out);
        assert!(!repo.join(".git").exists());
    }
}

#[test]
fn init_completes_an_interrupted_empty_database() {
    let lab = Lab::empty("init-empty-db");
    let repo = lab.repo();
    lab.git(
        &lab.root,
        &["init", "-q", "-b", "main", repo.to_str().unwrap()],
    );
    fs::create_dir_all(lab.data()).unwrap();
    fs::write(lab.data().join("state.db"), []).unwrap();
    lab.write(&repo, "untracked", "keep me\n");
    lab.quiet(&repo, &["init"]);
    let main = lab.main();
    lab.quiet(&repo, &["init"]);
    assert_eq!(lab.main(), main);
    assert_eq!(lab.read(&repo, "untracked"), "keep me\n");
    assert!(repo.join(".git/hooks/post-commit").is_file());
}
