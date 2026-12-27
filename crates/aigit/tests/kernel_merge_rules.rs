//! Remembered merges follow the merge rules: a merge driver put in or taken
//! out takes effect at once, not when a side next records a version
//! (docs/core/merge.md).

use crate::common;
use crate::common::Lab;

fn mark_all_stale(lab: &Lab) {
    common::native_put_json(
        lab,
        common::native_key(29, &[common::NativeKeyPart::Text("")]),
        &serde_json::json!(["", 0]),
    );
}

// 装上合并驱动、拿掉合并驱动，已经算出的冲突马上按新的规则重算。
#[test]
fn a_merge_driver_takes_effect_at_once() {
    let lab = Lab::new("merge-rules");
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from w1");
    lab.set_line(&w2, "f.txt", 2, "from w2");
    lab.ok(&w1, &["sync"]);
    let seen = lab.ok(&w2, &["sync"]);
    assert_eq!(seen["status"]["conflicts"].as_array().unwrap().len(), 1);

    // A driver that keeps both sides, for every file.
    let repo = lab.repo();
    lab.git(
        &repo,
        &[
            "config",
            "merge.both.driver",
            "git merge-file --union %A %O %B",
        ],
    );
    lab.git(&repo, &["config", "merge.default", "both"]);
    let calm = lab.ok(&w2, &["sync"]);
    assert!(
        calm["status"]["conflicts"].as_array().unwrap().is_empty(),
        "{calm}"
    );
    assert_eq!(lab.count("conflict_cleared", None), 2);

    // Taken out again: the conflict is back.
    lab.git(&repo, &["config", "--unset", "merge.default"]);
    let back = lab.ok(&w2, &["sync"]);
    assert_eq!(
        back["status"]["conflicts"].as_array().unwrap().len(),
        1,
        "{back}"
    );
    assert_eq!(lab.count("conflict_found", None), 4);
}

// #5: core.attributesFile、$XDG_CONFIG_HOME/git/attributes、diff.renames、diff.renameLimit、
// core.autocrlf 变更都会改变 merge_rules 指纹并刷新冲突与落地判断。
#[test]
fn global_attributes_and_diff_core_settings_invalidate_merge_cache() {
    let lab = Lab::new("rules-extra");
    let repo = lab.repo();
    let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
    lab.set_line(&w1, "f.txt", 2, "from-w1");
    lab.set_line(&w2, "f.txt", 2, "from-w2");
    lab.quiet(&w1, &["publish"]);
    let s0 = lab.ok(&w2, &["publish"]);
    assert_eq!(s0["status"]["conflicts"].as_array().unwrap().len(), 1);
    let fp0 = s0["status"]["merge_rules"].as_str().unwrap().to_string();

    // 1. core.attributesFile enables merge=union -> fingerprint changes, conflict clears, land succeeds.
    let attrs = lab.root.join("global-attrs");
    std::fs::write(&attrs, "f.txt merge=union\n").unwrap();
    lab.git(
        &repo,
        &["config", "core.attributesFile", attrs.to_str().unwrap()],
    );
    let s1 = lab.ok(&w2, &["status", "--no-plugins"]);
    let fp1 = s1["merge_rules"].as_str().unwrap().to_string();
    assert_ne!(fp1, fp0, "core.attributesFile must change merge_rules");
    assert!(
        s1["status"]["conflicts"].as_array().unwrap().is_empty(),
        "conflict must clear under core.attributesFile: {s1}"
    );

    // Unset core.attributesFile -> back to conflict.
    lab.git(&repo, &["config", "--unset", "core.attributesFile"]);
    let s2 = lab.ok(&w2, &["status", "--no-plugins"]);
    assert_eq!(s2["merge_rules"], fp0.as_str());
    assert_eq!(s2["status"]["conflicts"].as_array().unwrap().len(), 1);

    // 2. $XDG_CONFIG_HOME/git/attributes takes effect when core.attributesFile is unset.
    let xdg = lab.root.join("xdg");
    std::fs::create_dir_all(xdg.join("git")).unwrap();
    std::fs::write(xdg.join("git/attributes"), "f.txt merge=union\n").unwrap();
    let s3 = lab.run(
        &w2,
        &["status", "--no-plugins"],
        &[("XDG_CONFIG_HOME", xdg.to_str().unwrap())],
        None,
    );
    assert_eq!(s3.code, 0, "{} {}", s3.out, s3.err);
    assert_ne!(
        s3.json["merge_rules"],
        fp0.as_str(),
        "XDG attributes must change merge_rules: {}",
        s3.out
    );
    assert!(
        s3.json["status"]["conflicts"]
            .as_array()
            .unwrap()
            .is_empty(),
        "XDG attributes must clear conflict: {}",
        s3.out
    );

    // 3. diff.renames, diff.renameLimit, merge.renormalize each change merge_rules;
    // under renormalize, core.autocrlf and core.eol do too.
    let mut prev = fp0.clone();
    for (k, v) in [
        ("diff.renames", "false"),
        ("diff.renameLimit", "5"),
        ("merge.renormalize", "true"),
        ("core.autocrlf", "input"),
        ("core.eol", "lf"),
    ] {
        lab.git(&repo, &["config", k, v]);
        let st = lab.ok(&w2, &["status", "--no-plugins"]);
        let next = st["merge_rules"].as_str().unwrap().to_string();
        assert_ne!(next, prev, "{k}={v} must change merge_rules");
        prev = next;
    }

    // 4. Actual land under core.attributesFile succeeds rather than being rejected by stale cache.
    lab.git(
        &repo,
        &["config", "core.attributesFile", attrs.to_str().unwrap()],
    );
    lab.git(&repo, &["config", "--unset", "diff.renames"]);
    lab.git(&repo, &["config", "--unset", "merge.renormalize"]);
    assert_eq!(lab.ok(&w1, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let landed = lab.ok(&w2, &["land"]);
    assert_eq!(landed["entry"]["state"], "landed", "{landed}");
}

// #14: AIGIT_NO_LIB=1 与含 includeIf / extensions.worktreeConfig 的仓库里，status 返回新
// merge_rules 指纹的同时立刻同步规则并刷新冲突，不返回新指纹配旧冲突。
#[test]
fn status_syncs_rules_under_no_lib_and_include_if() {
    for mode in ["nolib", "includeif"] {
        let mut lab = Lab::new(&format!("rules-sync-{mode}"));
        let repo = lab.repo();
        if mode == "nolib" {
            lab.env.push(("AIGIT_NO_LIB".into(), "1".into()));
        } else {
            let inc = lab.root.join("extra.gitconfig");
            std::fs::write(&inc, "[user]\n\tname = tester\n").unwrap();
            let cfg_path = repo.join(".git/config");
            let mut txt = std::fs::read_to_string(&cfg_path).unwrap();
            txt.push_str(&format!(
                "\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
                lab.root.display(),
                inc.display()
            ));
            std::fs::write(&cfg_path, txt).unwrap();
        }
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
        lab.set_line(&w1, "f.txt", 2, "from-w1");
        lab.set_line(&w2, "f.txt", 2, "from-w2");
        lab.quiet(&w1, &["publish"]);
        let pub2 = lab.ok(&w2, &["publish"]);
        assert_eq!(pub2["status"]["conflicts"].as_array().unwrap().len(), 1);
        let fp1 = pub2["status"]["merge_rules"].as_str().unwrap().to_string();

        // Switch merge rule and run plain `aigit status` (not sync/publish).
        lab.git(&repo, &["config", "merge.default", "union"]);
        let st = lab.ok(&w2, &["status", "--no-plugins"]);
        let fp2 = st["merge_rules"].as_str().unwrap().to_string();
        assert_ne!(fp2, fp1, "{mode}: merge_rules must update");
        assert!(
            st["status"]["conflicts"].as_array().unwrap().is_empty(),
            "{mode}: status must not return new merge_rules with stale conflicts: {st}"
        );
    }
}

// #6: 并发切换合并规则时，旧规则下刚算完的 merge-tree 不会投毒新规则的 merges 缓存。
#[test]
fn concurrent_rule_switch_cannot_poison_merges_cache() {
    let mut lab = Lab::new("rules-poison");
    lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
    let repo = lab.repo();
    let w1 = lab.connect("w1");

    // R1: custom merge driver that always conflicts, leaving its mark in the file.
    lab.git(
        &repo,
        &["config", "merge.drv.driver", "echo undecided >> %A; exit 1"],
    );
    lab.git(&repo, &["config", "merge.default", "drv"]);

    lab.set_line(&w1, "f.txt", 2, "from-w1");
    lab.quiet(&w1, &["publish"]);

    let w2_change = "22223333444455556666777788889999";
    let main = lab.main();
    // Build a commit for w2_change on main with conflicting line 2, and publish via `request`
    // so P1 runs `after_publish` -> `merge3` exactly once (no second `report_with` catch_up).
    let w2_blob = {
        let mut child = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(common::LINES.replace("2\n", "from-w2\n").as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let g_blob = lab.git(&repo, &["rev-parse", &format!("{main}:g.txt")]);
    let w2_tree = {
        let mut child = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["mktree"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        let input = format!("100644 blob {w2_blob}\tf.txt\n100644 blob {g_blob}\tg.txt\n");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let w2_commit = {
        let mut child = std::process::Command::new("git")
            .current_dir(&repo)
            .args(["commit-tree", &w2_tree, "-p", &main])
            .env("HOME", &lab.root)
            .env("GIT_CONFIG_GLOBAL", lab.root.join("gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        let msg = format!("w2\n\nAigit-Change: {w2_change}\n");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(msg.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let pub_req = serde_json::json!({
        "protocol": 2, "op": "publish", "change": w2_change, "commit": w2_commit
    })
    .to_string();

    let gate = lab.root.join("poison-gate");
    std::fs::create_dir_all(&gate).unwrap();
    let pause = format!("merge3_after_git={}", gate.display());

    // Start P1 (`publish` request) under R1 and pause it right after `git merge-tree` returns conflict.
    let p1 = std::thread::scope(|s| {
        let h = s.spawn(|| {
            lab.run(
                &repo,
                &["request"],
                &[("AIGIT_TEST_PAUSE", pause.as_str())],
                Some(&pub_req),
            )
        });
        lab.wait_until("P1 paused after git merge-tree", || {
            gate.join("reached").exists() || h.is_finished()
        });
        assert!(gate.join("reached").exists(), "pause point must be hit");

        // While P1 is paused, P2 switches rules to R2 (clean union merge) and runs `ls`.
        lab.git(&repo, &["config", "merge.default", "union"]);
        lab.ok(&repo, &["ls"]);

        // Release P1 so it attempts to write its R1 conflict result into `merges`.
        std::fs::write(gate.join("go"), "").unwrap();
        h.join().unwrap()
    });
    assert_eq!(p1.code, 0, "{} {}", p1.out, p1.err);

    // Force full conflict refresh under R2: must NOT see R1's poisoned conflict!
    mark_all_stale(&lab);
    lab.ok(&repo, &["ls"]);
    let st = lab.ok(&repo, &["show", w2_change]);
    assert!(
        st["conflicts"].as_array().unwrap().is_empty(),
        "R1 result must not poison R2 cache: {st}"
    );

    // Landing w1 then w2_change under R2 must succeed cleanly.
    lab.quiet(&w1, &["land", "--no-wait"]);
    lab.settle();
    let enq = lab.request(serde_json::json!({
        "op": "enqueue",
        "change": w2_change,
        "version": w2_commit,
    }));
    assert_eq!(enq.code, 0, "{}", enq.out);
    lab.settle();
    let shown = lab.quiet(&repo, &["show", w2_change]);
    assert_eq!(shown["queue"]["state"], "landed", "{shown}");
}

fn enable_fallback_mode(lab: &mut Lab, mode: &str) {
    let repo = lab.repo();
    match mode {
        "nolib" => lab.env.push(("AIGIT_NO_LIB".into(), "1".into())),
        "includeif" => {
            let inc = lab.root.join("extra.gitconfig");
            std::fs::write(&inc, "[user]\n\tname = tester\n").unwrap();
            let cfg_path = repo.join(".git/config");
            let mut txt = std::fs::read_to_string(&cfg_path).unwrap();
            txt.push_str(&format!(
                "\n[includeIf \"gitdir:{}/\"]\n\tpath = {}\n",
                lab.root.display(),
                inc.display()
            ));
            std::fs::write(&cfg_path, txt).unwrap();
        }
        "worktree_config" => {
            lab.git(&repo, &["config", "extensions.worktreeConfig", "true"]);
        }
        other => panic!("unknown fallback mode: {other}"),
    }
}

fn conflict_rows(lab: &Lab) -> i64 {
    common::native_json_rows(lab, 27).len() as i64
}

// W13: AIGIT_NO_LIB=1、includeIf、extensions.worktreeConfig 下切换合并规则后，
// op: main/changes/latest/close 和空闲目录的 aigit status 都要同步规则并重算冲突。
#[test]
fn rule_switch_recomputes_conflicts_for_all_entries_under_fallback_modes() {
    for mode in ["nolib", "includeif", "worktree_config"] {
        for entry in ["main", "changes", "latest", "close", "idle_status"] {
            let mut lab = Lab::new(&format!("w13-{mode}-{entry}"));
            lab.env.push(("AIGIT_NO_RUNNER".into(), "1".into()));
            enable_fallback_mode(&mut lab, mode);
            let repo = lab.repo();
            let (w1, w2, idle) = (lab.connect("w1"), lab.connect("w2"), lab.connect("idle"));
            lab.set_line(&w1, "f.txt", 2, "from-w1");
            lab.set_line(&w2, "f.txt", 2, "from-w2");
            lab.quiet(&w1, &["publish"]);
            lab.quiet(&w2, &["publish"]);
            let c1 = lab.change(&w1);
            let c2 = lab.change(&w2);
            assert_eq!(conflict_rows(&lab), 1, "{mode}/{entry}: initial conflict");

            let c3 = (entry == "close").then(|| {
                let w = lab.connect("w3");
                lab.write(&w, "other.txt", "x\n");
                lab.quiet(&w, &["publish"]);
                lab.change(&w)
            });

            let trigger = |tag: &str, expect_conflicts: i64| match entry {
                "main" => {
                    let r = lab.request(serde_json::json!({"op": "main"}));
                    assert_eq!(r.code, 0, "{mode}/{entry}/{tag}: {}", r.out);
                }
                "changes" => {
                    let r = lab.request(serde_json::json!({"op": "changes", "open": true}));
                    assert_eq!(r.code, 0, "{mode}/{entry}/{tag}: {}", r.out);
                    let list = r.json["changes"].as_array().unwrap();
                    let found = list.iter().find(|c| c["id"] == c1.as_str()).unwrap();
                    assert_eq!(
                        found["conflict_count"], expect_conflicts,
                        "{mode}/{entry}/{tag}: {found}"
                    );
                }
                "latest" => {
                    let r = lab.request(serde_json::json!({
                        "op": "changes", "ids": [&c1, &c2], "with": ["conflicts"]
                    }));
                    assert_eq!(r.code, 0, "{mode}/{entry}/{tag}: {}", r.out);
                    let got = r.json["changes"][0]["conflicts"].as_array().unwrap().len() as i64;
                    assert_eq!(got, expect_conflicts, "{mode}/{entry}/{tag}: {}", r.out);
                }
                "close" => {
                    let id = c3.as_deref().unwrap();
                    let r = lab.request(serde_json::json!({"op": "close", "change": id}));
                    assert_eq!(r.code, 0, "{mode}/{entry}/{tag}: {}", r.out);
                }
                "idle_status" => {
                    let st = lab.ok(&idle, &["status", "--no-plugins"]);
                    assert!(st["status"].is_null(), "{mode}/{entry}/{tag}: {st}");
                }
                _ => unreachable!(),
            };

            // Switch to union merge -> conflicts must clear on this entry alone.
            lab.git(&repo, &["config", "merge.default", "union"]);
            trigger("clear", 0);
            assert_eq!(
                conflict_rows(&lab),
                0,
                "{mode}/{entry}: switching to union must recompute and clear conflicts"
            );

            // Switch back to default -> conflict must reappear on this entry alone.
            lab.git(&repo, &["config", "--unset", "merge.default"]);
            trigger("restore", 1);
            assert_eq!(
                conflict_rows(&lab),
                1,
                "{mode}/{entry}: unsetting union must recompute and restore conflicts"
            );
        }
    }
}

// 机器之间比较的指纹只看改变合并结果的规则：Git for Windows 自带的换行、LFS 过滤、
// diff 驱动和 textconv，以及不分大小写的盘自动写的 core.ignoreCase，都不让两台机器报不一致；
// 属性文件里管合并的行（含 binary 和自定义的宏）照样算。
#[test]
fn installation_defaults_leave_the_machine_fingerprint_alone() {
    let lab = Lab::new("rules-portable");
    let repo = lab.repo();
    let w1 = lab.connect("w1");
    let fp = |lab: &Lab| {
        lab.ok(&w1, &["status", "--no-plugins"])["merge_rules"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let fp0 = fp(&lab);

    let attrs = lab.root.join("win-attrs");
    std::fs::write(&attrs, "*.pdf\tdiff=astextplain\n*.doc diff=astextplain\n").unwrap();
    for (k, v) in [
        ("core.autocrlf", "true"),
        ("core.ignoreCase", "true"),
        ("filter.lfs.clean", "git-lfs clean -- %f"),
        ("filter.lfs.smudge", "git-lfs smudge -- %f"),
        ("filter.lfs.required", "true"),
        ("diff.astextplain.textconv", "astextplain"),
        ("core.attributesFile", attrs.to_str().unwrap()),
    ] {
        lab.git(&repo, &["config", k, v]);
    }
    assert_eq!(
        fp(&lab),
        fp0,
        "installation defaults must not change merge_rules"
    );

    std::fs::write(&attrs, "*.pdf diff=astextplain\n*.bin binary\n").unwrap();
    let fp1 = fp(&lab);
    assert_ne!(fp1, fp0, "a binary attribute changes merges");

    std::fs::write(
        &attrs,
        "*.pdf diff=astextplain\n*.bin binary\n[attr]keep merge=union\n*.k keep\n",
    )
    .unwrap();
    assert_ne!(fp(&lab), fp1, "a macro that sets merge= counts");

    // Under renormalize the line-ending settings count again.
    std::fs::write(&attrs, "*.pdf diff=astextplain\n").unwrap();
    lab.git(&repo, &["config", "merge.renormalize", "true"]);
    let fp2 = fp(&lab);
    lab.git(&repo, &["config", "core.autocrlf", "input"]);
    assert_ne!(
        fp(&lab),
        fp2,
        "core.autocrlf counts under merge.renormalize"
    );
}

#[path = "kernel_merge_rules/idle_driver.rs"]
mod idle_driver;
#[path = "kernel_merge_rules/version_noop.rs"]
mod version_noop;
