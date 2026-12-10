//! 内核主干历史核对、合并基础、冲突重算、合并规则缓存与说明原样保留的属性测试
//! （B01–B07，docs/core/acceptance.md #14, #33；docs/core/storage.md、merge.md）。

mod common;

use common::{Lab, MAIN};
use proptest::prelude::*;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug)]
enum HistoryOp {
    Land(usize),
    GitCommit(usize),
    ResetBack,
    MergeSecondParent,
}

fn arb_history_op() -> impl Strategy<Value = HistoryOp> {
    prop_oneof![
        (1usize..=8).prop_map(HistoryOp::Land),
        (1usize..=8).prop_map(HistoryOp::GitCommit),
        Just(HistoryOp::ResetBack),
        Just(HistoryOp::MergeSecondParent),
    ]
}

fn first_parent_landed_versions(lab: &Lab) -> BTreeSet<String> {
    let raw = lab.git(
        &lab.repo(),
        &["log", "--first-parent", "--format=%B%x1e", MAIN],
    );
    let mut out = BTreeSet::new();
    for msg in raw.split('\u{1e}') {
        let trimmed = msg.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        // 只认最后一个段落里的 trailer。
        let last_para = trimmed.rsplit("\n\n").next().unwrap_or(trimmed);
        for line in last_para.lines() {
            if let Some(ver) = line.strip_prefix("Aigit-Version:") {
                out.insert(ver.trim().to_string());
            }
        }
    }
    out
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B01：主干被改写、退回或原主干放到合并提交第二父提交时，核对必须按第一父提交线完整重读
    // （来源：215fc81、904bcdc、2a42643 H1/H4）。
    // 不变量：无论主干经历落地、普通提交、reset 退回还是二父合并，核对后各改动的 landed 集合
    // 严格等于当前主干第一父提交线上出现的 Aigit-Version 集合。
    #[test]
    fn b01_first_parent_reconcile_tracks_rewrites_and_merges(
        first_line in 1usize..=8,
        rest in prop::collection::vec(arb_history_op(), 1..=4),
    ) {
        let lab = Lab::new("prop-b01");
        lab.no_follow();
        let repo = lab.repo();
        let mut tracked_changes: Vec<String> = Vec::new();
        let mut ops = Vec::with_capacity(1 + rest.len());
        ops.push(HistoryOp::Land(first_line));
        ops.extend(rest);

        for (i, op) in ops.iter().enumerate() {
            match op {
                HistoryOp::Land(line) => {
                    let w = lab.connect(&format!("w{i}"));
                    lab.set_line(&w, "f.txt", *line, &format!("land-{i}"));
                    let r = lab.ok(&w, &["land"]);
                    lab.settle();
                    if r["entry"]["state"] == "landed"
                        && let Some(ch) = r["entry"]["change"].as_str()
                    {
                        tracked_changes.push(ch.to_string());
                    }
                }
                HistoryOp::GitCommit(n) => {
                    lab.write(&repo, "g.txt", &format!("git-{i}-{n}\n"));
                    lab.git(&repo, &["add", "g.txt"]);
                    lab.git(&repo, &["commit", "-q", "-m", &format!("git {i}")]);
                    lab.ok(&repo, &["status"]);
                }
                HistoryOp::ResetBack => {
                    let count = lab.commits_on_main();
                    if count > 1 {
                        let target = lab.git(&repo, &["rev-parse", &format!("{MAIN}~1")]);
                        lab.git(&repo, &["update-ref", MAIN, &target]);
                        lab.git(&repo, &["reset", "--hard", "-q", &target]);
                        lab.ok(&repo, &["status"]);
                    }
                }
                HistoryOp::MergeSecondParent => {
                    // 把当前主干放到合并提交的第二父提交那一侧，新主干的第一个父提交是根提交。
                    let root = lab
                        .git(&repo, &["rev-list", "--max-parents=0", MAIN])
                        .lines()
                        .next()
                        .unwrap()
                        .to_string();
                    let cur = lab.main();
                    if root != cur {
                        let tree = lab.git(&repo, &["rev-parse", &format!("{cur}^{{tree}}")]);
                        let merged = lab.git(
                            &repo,
                            &[
                                "commit-tree",
                                &tree,
                                "-p",
                                &root,
                                "-p",
                                &cur,
                                "-m",
                                "second-parent-merge",
                            ],
                        );
                        lab.git(&repo, &["update-ref", MAIN, &merged]);
                        lab.git(&repo, &["reset", "--hard", "-q", &merged]);
                        lab.ok(&repo, &["status"]);
                    }
                }
            }
        }

        // 核对每个记录过的改动：show 报告的 landed 版本集合必须严格等于主干第一父提交线上的集合。
        let on_line = first_parent_landed_versions(&lab);
        let mut reported = BTreeSet::new();
        for ch in tracked_changes {
            let show = lab.ok(&repo, &["show", &ch]);
            for l in show["landed"].as_array().cloned().unwrap_or_default() {
                if let Some(v) = l["version"].as_str() {
                    reported.insert(v.to_string());
                }
            }
        }
        prop_assert_eq!(reported, on_line);
    }

    // B02：提交说明里的 Aigit-* 行只认最后一个段落（storage.md：落地提交“末尾写着它来自哪个版本”），
    // 正文前面段落里的同样字样不是落地说明行：这个提交照常进主干，不算落地（来源：215fc81）。
    #[test]
    fn b02_non_trailer_aigit_lines_ignored(
        prefix in "[a-zA-Z0-9][a-zA-Z0-9 ]{0,11}",
        tail in "[a-zA-Z0-9][a-zA-Z0-9 ]{0,11}",
    ) {
        let lab = Lab::new("prop-b02");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, "edit");
        let ver = lab.quiet(&w, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        let ch = lab.change(&w);

        // 在 main 分支提交说明的非末尾段落里写上真实存在的改动号和版本号。
        let repo = lab.repo();
        lab.write(&repo, "g.txt", &format!("{prefix}\n{tail}\n"));
        lab.git(&repo, &["add", "g.txt"]);
        let msg = format!("{prefix}\n\nAigit-Change: {ch}\nAigit-Version: {ver}\n\nfooter: {tail}");
        lab.git(&repo, &["commit", "-q", "-m", &msg]);
        let commit = lab.git(&repo, &["rev-parse", "HEAD"]);

        let show = lab.ok(&repo, &["show", &ch]);
        // 这个提交不是落地提交：不按 landing_outside 拒收，照常进主干。
        let on_main = lab.git_code(&repo, &["merge-base", "--is-ancestor", &commit, MAIN]).0;
        prop_assert_eq!(on_main, 0, "a commit without Aigit-* trailers must reach main");
        prop_assert!(
            show["landed"].as_array().unwrap().is_empty(),
            "non-trailer Aigit-* lines must not count as landed: {show}"
        );
    }

    // B03：合并基础的例外（merge.md“合并只有一条规则”）：同一改动较早的一版已落地、这一版的基线
    // 不含那次落地时，基础是“这一版的基线加上已落地的那一版”。先落一部分、接着改（含跟上主干后
    // 在别人改过的文件上接着改）不和自己冲突，二次落地后主干保留三方的修改（来源：904bcdc）。
    #[test]
    fn b03_effective_base_preserves_other_landings_across_bases(
        follow_before_partial in any::<bool>(),
        val_a in "[a-z]{3,6}",
        val_b in "[a-z]{3,6}",
        val_b2 in "[a-z]{3,6}",
    ) {
        let lab = Lab::new("prop-b03");
        if !follow_before_partial {
            lab.no_follow();
        }
        let wb = lab.connect("wb");
        lab.write(&wb, "h.txt", &format!("h-{val_b}\n"));
        let v1 = lab.quiet(&wb, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        let ch_b = lab.change(&wb);

        // 另一目录 A 改 g.txt 并落地。
        let wa = lab.connect("wa");
        lab.write(&wa, "g.txt", &format!("g-{val_a}\n"));
        prop_assert_eq!(&lab.ok(&wa, &["land"])["entry"]["state"], "landed");
        lab.settle();

        // B 里加独立文件 x.txt 记下新一版，然后只把较早的 v1 落到主干。
        lab.write(&wb, "x.txt", &format!("x-{val_b2}\n"));
        lab.quiet(&wb, &["publish"]);
        lab.no_follow();
        let enq = lab.request(json!({"op": "enqueue", "change": ch_b, "version": v1}));
        prop_assert_eq!(enq.code, 0, "{} {}", enq.out, enq.err);
        lab.quiet(&lab.repo(), &["queue", "run"]);

        // B 已经跟上了 A 的 g.txt 时，再接着改 g.txt 不和主干冲突。
        if follow_before_partial {
            lab.write(&wb, "g.txt", &format!("g-{val_a}\nplus-{val_b2}\n"));
            lab.quiet(&wb, &["publish"]);
        }
        let st = lab.ok(&wb, &["status"]);
        prop_assert!(
            st["status"]["conflicts"].as_array().unwrap().is_empty(),
            "partial landing with different base must not create false conflict: {st}"
        );
        prop_assert_eq!(&lab.ok(&wb, &["land"])["entry"]["state"], "landed");
        prop_assert_eq!(lab.on_main("h.txt"), format!("h-{val_b}"));
        prop_assert_eq!(lab.on_main("x.txt"), format!("x-{val_b2}"));
        if follow_before_partial {
            prop_assert_eq!(lab.on_main("g.txt"), format!("g-{val_a}\nplus-{val_b2}"));
        } else {
            prop_assert_eq!(lab.on_main("g.txt"), format!("g-{val_a}"));
        }
    }

    // B04：冲突重算不会漏（merge.md“重算不会漏”）：记版本或推进主干之后、重算之前进程被杀，
    // 下一条普通命令补算，冲突集合和是否改同一行严格吻合（来源：215fc81、d4d3104、fe35bde）。
    #[test]
    fn b04_conflict_recompute_recovers_after_failpoint(
        same_line in any::<bool>(),
        line_a in 1usize..=4,
        after_main in any::<bool>(),
    ) {
        let lab = Lab::new("prop-b04");
        lab.no_follow();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");
        // git 三方合并把相邻行也算冲突，不冲突时隔开几行。
        let line_b = if same_line { line_a } else { line_a + 5 };
        lab.set_line(&w1, "f.txt", line_a, "w1-edit");
        lab.set_line(&w2, "f.txt", line_b, "w2-edit");

        lab.quiet(&w1, &["publish"]);
        let fp = if after_main { "after_main" } else { "after_version" };
        let died = if after_main {
            // 主干推进发生在处理队列的程序里：挂上 pre-land hook 让队列由 queue run 推进，死在推进主干之后。
            lab.hook("cat > /dev/null; exit 0");
            lab.quiet(&w2, &["publish"]);
            lab.quiet(&w1, &["land", "--no-wait"]);
            lab.run(
                &lab.repo(),
                &["queue", "run"],
                &[("AIGIT_FAILPOINT", fp), ("AIGIT_NO_RUNNER", "1")],
                None,
            )
        } else {
            lab.run(&w2, &["publish"], &[("AIGIT_FAILPOINT", fp), ("AIGIT_NO_RUNNER", "1")], None)
        };
        prop_assert_eq!(died.code, 86, "failpoint {} must fire: {} {}", fp, died.out, died.err);

        // 下一次普通 status 补完滞后的重算。
        let st = lab.ok(&w2, &["status"]);
        let conflicts = st["status"]["conflicts"].as_array().unwrap();
        if same_line {
            prop_assert_eq!(conflicts.len(), 1, "expected conflict after catch-up: {}", st);
        } else {
            prop_assert!(conflicts.is_empty(), "expected no conflict after catch-up: {}", st);
        }
    }

    // B05：合并结果按合并规则和三棵树认（merge.md“合并结果记在库里”）：装上、拿掉合并驱动
    // 马上生效，不用等哪一边记新版本；git 库答不了（AIGIT_NO_LIB=1）时改用 git 进程读，不跳过
    // （来源：W-20261207-002）。
    #[test]
    fn b05_merge_cache_invalidates_on_rule_change(
        line in 1usize..=8,
        a_val in "[a-z]{3,6}",
        b_val in "[a-z]{3,6}",
    ) {
        prop_assume!(a_val != b_val);
        let lab = Lab::new("prop-b05");
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
        lab.set_line(&w1, "f.txt", line, &a_val);
        lab.set_line(&w2, "f.txt", line, &b_val);
        lab.ok(&w1, &["sync"]);
        let first = lab.ok(&w2, &["sync"]);
        prop_assert_eq!(first["status"]["conflicts"].as_array().unwrap().len(), 1);

        // 装上合并驱动（union）：三棵树没变，结果也要重算。
        let repo = lab.repo();
        lab.git(
            &repo,
            &["config", "merge.both.driver", "git merge-file --union %A %O %B"],
        );
        lab.git(&repo, &["config", "merge.default", "both"]);
        let calm = lab.ok(&w2, &["status"]);
        prop_assert!(
            calm["status"]["conflicts"].as_array().unwrap().is_empty(),
            "cache must invalidate when merge.default is added: {calm}"
        );
        // 拿掉驱动后冲突重新出现。
        lab.git(&repo, &["config", "--unset", "merge.default"]);
        let back = lab.ok(&w2, &["status"]);
        prop_assert_eq!(back["status"]["conflicts"].as_array().unwrap().len(), 1, "{}", back);
    }

    // B06：文件按哪份 .gitattributes 处理看对方树里的那份（merge.md“合并只有一条规则”），
    // 和命令在哪个目录里运行、那里没提交的文件无关；跨 2.45 接树边界（2.43–2.45）都一样
    // （来源：2a42643 H5、W-20261207-002）。
    #[test]
    fn b06_gitattributes_from_commit_and_git_version_compat(
        git_ver in prop::sample::select(vec!["2.43.0", "2.44.0", "2.45.0"]),
        line in 1usize..=8,
    ) {
        let mut lab = Lab::new("prop-b06");
        lab.env
            .push(("AIGIT_TEST_GIT_VERSION".into(), git_ver.to_string()));
        let (w1, w2) = (lab.connect("w1"), lab.connect("w2"));
        // 主仓库目录和两个工作目录里各放一个没提交的 .gitattributes（想把 f.txt 改成 union）。
        for dir in [lab.repo(), w1.clone(), w2.clone()] {
            lab.write(&dir, ".gitattributes", "*.txt merge=union\n");
        }
        lab.set_line(&w1, "f.txt", line, "side-1");
        lab.set_line(&w2, "f.txt", line, "side-2");
        // 不让它进版本：只测“目录里的文件不算数”。
        lab.write(&lab.repo().join(".git/info"), "exclude", ".gitattributes\n");
        lab.ok(&w1, &["sync"]);
        let seen = lab.ok(&w2, &["sync"]);
        prop_assert_eq!(
            seen["status"]["conflicts"].as_array().unwrap().len(),
            1,
            "local uncommitted .gitattributes leaked or merge failed on git {}: {}",
            git_ver,
            seen
        );
    }

    // B07：落地说明是请求落地时给的那段话（storage.md），含 Aigit- 开头、引号与标点时原样保留；
    // 主干上的 git notes 经 status 的 main_note.text 原样读回（acceptance #156）
    // （来源：d4d3104、2a42643 H2/M10）。
    #[test]
    fn b07_special_chars_in_metadata_and_notes_roundtrip(
        body in "[a-zA-Z0-9][a-zA-Z0-9_\\- '\",:;]{0,14}[a-zA-Z0-9]",
        aigit_prefix in any::<bool>(),
        multiline_note in any::<bool>(),
    ) {
        let lab = Lab::new("prop-b07");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 3, &body);
        let title = if aigit_prefix {
            format!("Aigit-Fake: {body}")
        } else {
            format!("T-{body}")
        };
        let r = lab.ok(&w, &["land", "-m", &title]);
        prop_assert_eq!(&r["entry"]["state"], "landed");
        let main = lab.main();
        let ch = r["entry"]["change"].as_str().unwrap();

        let commit_msg = lab.git(&lab.repo(), &["log", "-1", "--format=%B", &main]);
        prop_assert!(
            commit_msg.starts_with(&title),
            "landing message altered: {commit_msg:?} vs {title:?}"
        );

        let note_text = if multiline_note {
            format!("line1\u{1e}{body}\nline2")
        } else {
            format!("note:{body}")
        };
        lab.git(
            &lab.repo(),
            &["notes", "--ref=aigit", "append", "-m", &note_text, &main],
        );
        let st = lab.ok(&lab.repo(), &["status"]);
        prop_assert_eq!(&st["main_note"]["text"], &Value::String(note_text));
        let shown = lab.ok(&lab.repo(), &["show", ch]);
        prop_assert_eq!(shown["landed"].as_array().map_or(0, Vec::len), 1, "{}", shown);
    }
}
