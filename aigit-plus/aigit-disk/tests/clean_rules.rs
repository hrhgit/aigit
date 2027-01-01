//! 清什么、留什么、配置 `aigit-disk.cache`、`clean -n`、`clean <工作目录>` 和 `du`（方案第 1、2、3、8 条）。

use crate::common::{Lab, make_plain_dir, make_shared_cache, make_tagged_cache, set_tree_age};
use std::fs;

#[test]
fn enough_space_keeps_every_cache_until_now_is_requested() {
    let lab = Lab::new("space-ok");
    lab.config_set("aigit-disk.minFree", "0%");
    let worktree = make_tagged_cache(&lab.repo(), "target", 700_000, 4096);
    let center = make_shared_cache(&lab.data_dir(), "test/cache/shared", 700_000, 4096);

    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.json["center"]["caches"][0]["reason"], "space_ok");
    for out in [lab.disk(&["clean", "--json"]), lab.sweep()] {
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
    }
    let kept = lab.disk(&["clean", "-n", "--json"]);
    assert_eq!(kept.json["cleaned"], serde_json::json!([]));
    assert_eq!(kept.json["kept"][0]["reason"], "space_ok");
    assert!(worktree.exists() && center.exists());
    assert!(lab.disk(&["clean"]).out.contains("--now"));

    let now = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(now.code, 0, "{} {}", now.out, now.err);
    assert!(!worktree.exists() && !center.exists());
}

#[test]
fn many_shared_entries_of_one_owner_take_one_line_and_clean_one_by_one() {
    let lab = Lab::new("fold-center");
    lab.config_set("aigit-disk.minFree", "0%");
    let entries: Vec<_> = (0..7)
        .map(|i| {
            let rel = format!("warm/v1/rust/group/{i}");
            make_shared_cache(&lab.data_dir(), &rel, 20_000 + i, 4096)
        })
        .collect();
    let alone = make_shared_cache(&lab.data_dir(), "test/cache/one", 20_000, 4096);

    let caches = lab.disk(&["du", "--json"]).json["center"]["caches"].clone();
    assert_eq!(caches.as_array().unwrap().len(), 8);
    for args in [["du"].as_slice(), &["clean", "-n"]] {
        let text = lab.disk(args).out;
        assert!(!text.contains("warm/v1/rust"), "{text}");
        assert_eq!(text.matches("7 块").count(), 1, "{text}");
        assert!(text.contains(alone.to_str().unwrap()), "{text}");
    }

    // 超额时只清最久没用的那几份，其余照用。
    let total: u64 = caches
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["bytes"].as_u64().unwrap())
        .sum();
    lab.config_set("aigit-disk.maxSize", &(total * 3 / 4).to_string());
    assert_eq!(lab.sweep().code, 0);
    assert!(!entries[6].exists() && !entries[5].exists());
    assert!(entries[0].exists() && alone.exists());
}

#[test]
fn oldest_caches_go_first_and_cleaning_stops_once_under_the_limit() {
    let lab = Lab::new("oldest-first");
    lab.config_set("aigit-disk.minFree", "0%");
    let center = lab.data_dir();
    let newer = make_shared_cache(&center, "test/cache/a-newer", 20_000, 65536);
    let older = make_tagged_cache(&center, "test/cache/b-older", 30_000, 65536);
    let recent = make_tagged_cache(&center, "test/cache/c-recent", 0, 65536);
    let du = lab.disk(&["du", "--json"]);
    let total = du.json["totals"]["caches"].as_u64().unwrap();
    lab.config_set("aigit-disk.maxSize", &(total * 3 / 4).to_string());
    let clean = lab.disk(&["clean", "--json"]);
    assert_eq!(clean.code, 0, "{}", clean.err);
    assert_eq!(clean.json["tight"], false);
    assert!(!older.exists() && newer.exists() && recent.exists());

    // 一直紧：清到只剩刚写过的为止。
    lab.config_set("aigit-disk.minFree", "100%");
    let sweep = lab.sweep();
    assert_eq!(sweep.code, 0, "{}", sweep.err);
    assert!(!newer.exists() && recent.exists());
}

#[test]
fn cleans_tagged_ignored_and_center_caches_while_preserving_other_files() {
    let lab = Lab::new("clean-basic");
    let wt = lab.connect("wt1");

    // 1. 被忽略、带标记、超过 idle 的缓存 -> 应被清掉。
    let old_cache = make_tagged_cache(&wt, "target", 20_000, 16_384);
    // 2. 同工作目录里的 .env、未带标记的被忽略目录、未跟踪文件 -> 原样留着。
    lab.write(&wt, ".env", "SECRET=keep-me\n");
    let other_ignored = make_plain_dir(&wt, "other_ignored", 20_000, 8_192);
    lab.write(&wt, "untracked.txt", "keep untracked\n");
    // 3. 带标记但没被 git 忽略的目录 -> 不算缓存，不动。
    let unignored_tagged = make_tagged_cache(&wt, "tracked_like_cache", 20_000, 8_192);
    // 4. 被忽略但 CACHEDIR.TAG 签名错误的目录 -> 不算缓存，不动。
    let bad_tag_dir = wt.join("build");
    fs::create_dir_all(&bad_tag_dir).unwrap();
    fs::write(bad_tag_dir.join("CACHEDIR.TAG"), "Signature: deadbeef\n").unwrap();
    fs::write(bad_tag_dir.join("keep.bin"), vec![b'k'; 8_192]).unwrap();
    set_tree_age(&bad_tag_dir, 20_000);
    // 5. 中心数据目录里带标记的旧缓存 -> 应被清掉；disk/ 自己跳过。
    let center_cache = make_tagged_cache(&lab.data_dir(), "test/target", 20_000, 16_384);
    let self_disk_dir = make_tagged_cache(&lab.data_dir(), "disk/fake", 20_000, 4_096);

    // 先跑 du 核对分类。
    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    assert_eq!(du.json["ok"], true);
    let wt_row = du.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"].as_str().unwrap().ends_with("wt1"))
        .expect("wt1 in du");
    assert_eq!(wt_row["caches"].as_array().unwrap().len(), 1);
    let c0 = &wt_row["caches"][0];
    assert_eq!(c0["why"], "tag");
    assert!(c0.get("pattern").is_none(), "tag cache must omit pattern");
    assert!(c0.get("owner").is_none(), "worktree cache must omit owner");
    assert_eq!(c0["verdict"], "clean");
    assert!(c0["reason"].is_null());
    assert!(
        wt_row["untracked"]["bytes"].as_u64().unwrap() > 0,
        "unignored tagged dir must stay in untracked: {wt_row}"
    );
    assert!(
        wt_row["ignored"]["top"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["path"].as_str().unwrap().ends_with(".env")),
        ".env should be in ignored.top: {wt_row}"
    );
    let center_caches = du.json["center"]["caches"].as_array().unwrap();
    assert_eq!(
        center_caches.len(),
        1,
        "disk/ must be skipped: {center_caches:?}"
    );
    assert_eq!(center_caches[0]["owner"], "test");
    assert_eq!(center_caches[0]["verdict"], "clean");
    assert!(du.json["totals"]["cleanable"].as_u64().unwrap() > 0);

    // 跑 clean -n：什么都不改，也不建 state.json 或 lock。
    let dry = lab.disk(&["clean", "-n", "--json"]);
    assert_eq!(dry.code, 0, "{} {}", dry.out, dry.err);
    assert_eq!(dry.json["dry_run"], true);
    assert_eq!(dry.json["cleaned"].as_array().unwrap().len(), 2);
    assert!(old_cache.exists());
    assert!(center_cache.exists());
    assert!(!lab.data_dir().join("disk/state.json").exists());
    assert!(!lab.data_dir().join("disk/lock").exists());

    // 真跑 clean。
    let res = lab.disk(&["clean", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert_eq!(res.json["dry_run"], false);
    assert_eq!(res.json["cleaned"].as_array().unwrap().len(), 2);
    assert!(res.json["freed"].as_u64().unwrap() > 0);

    assert!(!old_cache.exists());
    assert!(!center_cache.exists());
    assert_eq!(lab.read(&wt, ".env"), "SECRET=keep-me\n");
    assert!(other_ignored.exists());
    assert_eq!(lab.read(&wt, "untracked.txt"), "keep untracked\n");
    assert!(unignored_tagged.exists());
    assert!(bad_tag_dir.exists());
    assert!(self_disk_dir.exists());
}

#[test]
fn config_cache_pattern_matches_nested_levels_and_keeps_outer_only() {
    let lab = Lab::new("cfg-cache");
    let wt = lab.connect("wt-node");

    // 根层、子目录层、以及另一个被忽略目录（build/）里的 node_modules。
    let root_nm = make_plain_dir(&wt, "node_modules", 20_000, 8_192);
    lab.write(&wt, "apps/web/app.js", "console.log(1)\n");
    lab.git(&wt, &["add", "apps/web/app.js"]);
    let sub_nm = make_plain_dir(&wt, "apps/web/node_modules", 20_000, 8_192);
    let nested_nm = make_plain_dir(&wt, "build/sub/node_modules", 20_000, 8_192);
    lab.write(&wt, "build/keep-ignored.txt", "keep\n");

    // 没配 aigit-disk.cache 时不动，du 里列在 ignored。
    let du_before = lab.disk(&["du", "--json"]).json;
    let row = du_before["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"].as_str().unwrap().ends_with("wt-node"))
        .unwrap();
    assert!(row["caches"].as_array().unwrap().is_empty());
    assert!(row["ignored"]["bytes"].as_u64().unwrap() > 0);
    let clean_before = lab.disk(&["clean", "--json"]).json;
    assert!(clean_before["cleaned"].as_array().unwrap().is_empty());
    assert!(root_nm.exists() && sub_nm.exists() && nested_nm.exists());

    // 配上 node_modules：三层都认成缓存且 why=config, pattern=node_modules；
    // 另外在 target/（带 tag）里放个 node_modules，验证“只留外面那块”。
    let outer_tag = make_tagged_cache(&wt, "target", 20_000, 8_192);
    let inner_nm = make_plain_dir(&wt, "target/node_modules", 20_000, 4_096);
    set_tree_age(&outer_tag, 20_000);

    lab.config_add("aigit-disk.cache", "node_modules");
    let du_after = lab.disk(&["du", "--json"]).json;
    let row2 = du_after["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["dir"].as_str().unwrap().ends_with("wt-node"))
        .unwrap();
    let caches = row2["caches"].as_array().unwrap();
    assert_eq!(
        caches.len(),
        4,
        "expected 3 node_modules + 1 outer target: {caches:?}"
    );
    let nm_caches: Vec<_> = caches.iter().filter(|c| c["why"] == "config").collect();
    assert_eq!(nm_caches.len(), 3, "{nm_caches:?}");
    for c in &nm_caches {
        assert_eq!(c["pattern"], "node_modules");
    }
    assert!(
        !caches
            .iter()
            .any(|c| c["path"].as_str().unwrap().ends_with("target/node_modules")),
        "inner cache under target must be deduped: {caches:?}"
    );

    let cleaned = lab.disk(&["clean", "--json"]).json;
    assert_eq!(cleaned["cleaned"].as_array().unwrap().len(), 4);
    assert!(!root_nm.exists());
    assert!(!sub_nm.exists());
    assert!(!nested_nm.exists());
    assert!(!outer_tag.exists() && !inner_nm.exists());
    // build/keep-ignored.txt 仍原样保留！
    assert_eq!(lab.read(&wt, "build/keep-ignored.txt"), "keep\n");
}

#[test]
fn clean_scoped_dirs_and_dry_run_text_explain_every_cache() {
    let lab = Lab::new("scoped-clean");
    let wt1 = lab.connect("wt1");
    let wt2 = lab.connect("wt2");

    let c1 = make_tagged_cache(&wt1, "target", 20_000, 8_192);
    let c2 = make_tagged_cache(&wt2, "target", 20_000, 8_192);
    let recent = make_tagged_cache(&lab.repo(), "target", 0, 8_192);
    lab.config_set("aigit-disk.idle", "10800");

    // dry-run 文字版必须对每块说清为什么清、为什么留。
    let dry_txt = lab.disk(&["clean", "-n"]);
    assert_eq!(dry_txt.code, 0, "{}", dry_txt.err);
    assert!(
        dry_txt.out.contains("将清") && dry_txt.out.contains("刚被写过"),
        "{}",
        dry_txt.out
    );

    // 只清 wt1：wt1 被清，wt2 和主仓库原样保留且出现在 kept 里。
    let scoped = lab.disk(&["clean", wt1.to_str().unwrap(), "--json"]);
    assert_eq!(scoped.code, 0, "{} {}", scoped.out, scoped.err);
    assert_eq!(scoped.json["cleaned"].as_array().unwrap().len(), 1);
    assert_eq!(scoped.json["kept"].as_array().unwrap().len(), 2);
    assert!(!c1.exists());
    assert!(c2.exists());
    assert!(recent.exists());

    // 传入不存在的路径显式报错。
    let bad = lab.disk(&["clean", "/nonexistent/worktree", "--json"]);
    assert_ne!(bad.code, 0);
    assert_eq!(bad.json["ok"], false);
    assert_eq!(bad.json["error"], "no_dir");
}

#[test]
fn cache_containing_worktree_is_protected_even_with_now() {
    let lab = Lab::new("wt-in-cache");
    let repo = lab.repo();
    let ignore = format!("{}tmp/\n", lab.read(&repo, ".gitignore"));
    lab.write(&repo, ".gitignore", &ignore);
    lab.git(&repo, &["add", ".gitignore"]);
    lab.git(&repo, &["commit", "-q", "-m", "ignore tmp"]);
    lab.config_add("aigit-disk.cache", "tmp");

    // 1. 在配成缓存的 tmp/ 里建工作目录 tmp/try，并留一个未提交文件和旧文件。
    lab.git(&repo, &["worktree", "add", "-q", "-b", "try-wt", "tmp/try"]);
    let wt_inside = repo.join("tmp/try");
    let wip_file = wt_inside.join("wip.txt");
    fs::write(&wip_file, "keep uncommitted work\n").unwrap();
    let tmp_root = repo.join("tmp");
    fs::write(tmp_root.join("old.bin"), vec![b'x'; 8_192]).unwrap();
    set_tree_age(&tmp_root, 20_000);

    // 2. 另一工作目录里同样配中 tmp 的旧缓存（里面没有工作目录）照常清掉。
    let wt_plain = lab.connect("wt-plain");
    let plain_tmp = make_plain_dir(&wt_plain, "tmp", 20_000, 8_192);

    // du 与 clean -n 均列出并标注 worktree 原因。
    let du = lab.disk(&["du", "--json"]);
    assert_eq!(du.code, 0, "{} {}", du.out, du.err);
    let main_caches = du.json["dirs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| {
            d["dir"]
                .as_str()
                .is_some_and(|path| std::fs::canonicalize(path).ok() == repo.canonicalize().ok())
        })
        .expect("main repo in du")["caches"]
        .as_array()
        .unwrap();
    assert_eq!(main_caches.len(), 1, "{main_caches:?}");
    assert_eq!(main_caches[0]["verdict"], "keep");
    assert_eq!(main_caches[0]["reason"], "worktree");

    let dry_txt = lab.disk(&["clean", "-n", "--now"]);
    assert_eq!(dry_txt.code, 0, "{} {}", dry_txt.out, dry_txt.err);
    assert!(
        dry_txt.out.contains("里面有工作目录，不动"),
        "{}",
        dry_txt.out
    );

    let plain_tmp_path = plain_tmp
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let res = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    let cleaned = res.json["cleaned"].as_array().unwrap();
    assert_eq!(cleaned.len(), 1, "{}", res.out);
    assert_eq!(cleaned[0]["path"], plain_tmp_path);
    assert!(!plain_tmp.exists());

    let kept = res.json["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{}", res.out);
    assert_eq!(kept[0]["verdict"], "keep");
    assert_eq!(kept[0]["reason"], "worktree");
    assert!(wt_inside.is_dir());
    assert_eq!(
        fs::read_to_string(&wip_file).unwrap(),
        "keep uncommitted work\n"
    );
}

#[test]
fn center_cache_containing_worktree_is_protected_even_with_now() {
    let lab = Lab::new("center-wt-in-cache");
    let repo = lab.repo();

    // 中心数据目录里的带标记缓存如果包含工作目录，同样标 worktree 不动。
    let center_cache = make_tagged_cache(&lab.data_dir(), "plug/cache", 20_000, 4_096);
    let center_wt = center_cache.join("nested-wt");
    lab.git(
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "center-nested-wt",
            center_wt.to_str().unwrap(),
        ],
    );
    let wip = center_wt.join("center-wip.txt");
    fs::write(&wip, "keep center work\n").unwrap();
    set_tree_age(&center_cache, 20_000);

    let res = lab.disk(&["clean", "--now", "--json"]);
    assert_eq!(res.code, 0, "{} {}", res.out, res.err);
    assert!(
        res.json["cleaned"].as_array().unwrap().is_empty(),
        "{}",
        res.out
    );
    let kept = res.json["kept"].as_array().unwrap();
    assert_eq!(kept.len(), 1, "{}", res.out);
    assert_eq!(kept[0]["verdict"], "keep");
    assert_eq!(kept[0]["reason"], "worktree");
    assert_eq!(fs::read_to_string(&wip).unwrap(), "keep center work\n");
}

#[test]
fn scoped_now_only_touches_the_named_worktree() {
    let lab = Lab::new("scoped-now");
    let wt = lab.connect("worker");
    let outside = make_tagged_cache(&lab.repo(), "target", 0, 4096);
    let inside = make_tagged_cache(&wt, "target", 0, 4096);
    for dry in [true, false] {
        let mut args = vec!["clean", "--now", "--json", wt.to_str().unwrap()];
        if dry {
            args.push("-n");
        }
        let out = lab.disk(&args);
        assert_eq!(out.code, 0, "{} {}", out.out, out.err);
        assert_eq!(out.json["cleaned"].as_array().unwrap().len(), 1);
        assert_eq!(inside.exists(), dry);
        assert!(outside.exists());
    }
}
