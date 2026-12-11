//! 工作目录这一边的属性测试：git 做到一半不动目录、并入中断后收敛、状态文件坏了找回改动、
//! 目录没了不取消排着的落地（B11）；`publish --path` 与被忽略的文件（B12）；名字、换 `main`
//! 分支、`AIGIT_NESTED` 与主检出钩子（B13）；转给插件的 `--json` 与新登记插件的起点（B15）；
//! 后台插件不占命令的输出管道（B25）。
//! 依据 docs/core/workdir.md、merge.md“断电之后”、main-branch.md、plugins.md 与
//! docs/core/acceptance/README.md #52, #79, #81。

mod common;

use common::{Lab, WAIT_LIMIT};
use proptest::prelude::*;
use std::fs;
use std::sync::mpsc;

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B11（workdir.md、merge.md“断电之后”；来源：215fc81、8021ccd、d4d3104、d29ba08、165c909、
    // 2a42643 H6/H7/H8）：
    // 1. git 自己的操作做到一半时 sync/publish/land/abandon 都不执行（git_busy），文件不动；
    // 2. 并入主干在中途被杀，再跑一次收敛，用户的修改不丢；
    // 3. aigit-work.json 坏了、空了或没了：找回原来的改动，不退回文件；
    // 4. 有排着的落地请求时目录没了：改动不关，请求不取消。
    #[test]
    fn b11_workdir_crash_recovery_and_git_busy_guard(
        edit_text in "[a-z0-9]{3,10}",
        sync_fp in prop::sample::select(vec!["merge_files", "merge_index", "merge_head"]),
        corrupt_kind in 0u8..3,
    ) {
        let lab = Lab::new("prop-b11");
        lab.no_follow();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");

        // w2 先落地 g.txt，w1 落在主干后面。
        lab.write(&w2, "g.txt", &format!("from-w2-{edit_text}\n"));
        prop_assert_eq!(&lab.ok(&w2, &["land"])["entry"]["state"], "landed");
        lab.settle();

        lab.set_line(&w1, "f.txt", 2, &edit_text);
        lab.quiet(&w1, &["publish"]);
        let ch = lab.change(&w1);
        let want_f = lab.read(&w1, "f.txt");

        // 1. MERGE_HEAD 在时写命令一律报 git_busy，文件不动。
        let w1_gitdir = lab.git(&w1, &["rev-parse", "--git-dir"]);
        let merge_head = w1.join(&w1_gitdir).join("MERGE_HEAD");
        let head_sha = lab.git(&w1, &["rev-parse", "HEAD"]);
        fs::write(&merge_head, format!("{head_sha}\n")).unwrap();
        for cmd in [&["sync"][..], &["publish"][..], &["land"][..], &["abandon"][..]] {
            let r = lab.run(&w1, cmd, &[("AIGIT_NO_RUNNER", "1")], None);
            prop_assert_ne!(r.code, 0);
            prop_assert_eq!(&r.json["error"], "git_busy", "cmd={:?} resp={}", cmd, r.json);
        }
        prop_assert_eq!(lab.read(&w1, "f.txt"), want_f.clone());
        fs::remove_file(&merge_head).unwrap();

        // 2. sync 在故障点被杀，再跑一次收敛，f.txt 的修改不丢。
        let died = lab.run(
            &w1,
            &["sync"],
            &[("AIGIT_FAILPOINT", sync_fp), ("AIGIT_NO_RUNNER", "1")],
            None,
        );
        prop_assert_eq!(died.code, 86, "failpoint {} must fire: {} {}", sync_fp, died.out, died.err);
        lab.quiet(&w1, &["sync"]);
        prop_assert_eq!(lab.read(&w1, "f.txt"), want_f.clone());
        prop_assert_eq!(lab.read(&w1, "g.txt"), format!("from-w2-{edit_text}\n"));

        // 3. 弄坏或删掉 aigit-work.json，再改再 sync：还是原来的改动，文件不退回。
        let state_file = w1.join(&w1_gitdir).join("aigit-work.json");
        match corrupt_kind {
            0 => fs::write(&state_file, "{broken json").unwrap(),
            1 => fs::write(&state_file, "").unwrap(),
            _ => fs::remove_file(&state_file).unwrap(),
        }
        lab.set_line(&w1, "f.txt", 3, &format!("{edit_text}-v2"));
        let want_f2 = lab.read(&w1, "f.txt");
        lab.quiet(&w1, &["sync"]);
        prop_assert_eq!(lab.change(&w1), ch.clone());
        prop_assert_eq!(lab.read(&w1, "f.txt"), want_f2);

        // 4. 排上队之后删掉目录：下一条命令不取消这个请求，也不关改动。
        lab.hook("cat > /dev/null; exit 0");
        let enq = lab.quiet(&w1, &["land", "--no-wait"]);
        let eid = enq["entry"]["entry"].as_i64().unwrap();
        fs::remove_dir_all(&w1).unwrap();
        lab.quiet(&lab.repo(), &["status"]);
        let entry = lab.entry(eid);
        prop_assert_eq!(&entry["state"], "queued", "removing workdir must not cancel: {}", entry);
        let show = lab.quiet(&lab.repo(), &["show", &ch]);
        prop_assert_eq!(&show["change"]["state"], "open", "{}", show);
    }

    // B12（acceptance #79, #81；workdir.md“并入主干”第 1 步；来源：d09a63f、52d7631、3c2cc43 #1）：
    // `publish --path` 的几种等价写法（相对、./、sub/../、绝对）记下的树和完整扫描一样，
    // 工作目录外的路径拒绝；被 git 忽略的文件挡在主干要新增的位置上时，sync 整次放弃
    // （changed，data.ignored 说出是哪个），不盖掉它。
    #[test]
    fn b12_publish_path_equivalents_and_ignored_file_protection(
        dir_a in "[a-z]{2,5}",
        dir_b in "[a-z]{2,5}",
        name in "[a-z]{2,6}",
        body in "[a-z0-9]{4,12}",
        style in 0u8..4,
    ) {
        let lab = Lab::new("prop-b12");
        lab.no_follow();
        let w1 = lab.connect("w1");
        let w2 = lab.connect("w2");
        let rel = format!("{dir_a}/{dir_b}/{name}.txt");
        let content = format!("{body}\n");
        lab.write(&w1, &rel, &content);
        lab.write(&w2, &rel, &content);

        let spelling = match style {
            0 => rel.clone(),
            1 => format!("./{rel}"),
            2 => format!("{dir_a}/{dir_b}/../{dir_b}/{name}.txt"),
            _ => w1.join(&rel).to_string_lossy().into_owned(),
        };
        let p1 = lab.quiet(&w1, &["publish", "--path", &spelling])["published"]
            .as_str()
            .unwrap()
            .to_string();
        let p2 = lab.quiet(&w2, &["publish"])["published"]
            .as_str()
            .unwrap()
            .to_string();
        let t1 = lab.git(&lab.repo(), &["rev-parse", &format!("{p1}^{{tree}}")]);
        let t2 = lab.git(&lab.repo(), &["rev-parse", &format!("{p2}^{{tree}}")]);
        prop_assert_eq!(
            t1,
            t2,
            "publish --path with spelling {:?} diverged from full publish",
            spelling
        );

        let outside = lab.root.join("outside.txt");
        fs::write(&outside, "x\n").unwrap();
        let bad = lab.run(
            &w1,
            &["publish", "--path", outside.to_str().unwrap()],
            &[("AIGIT_NO_RUNNER", "1")],
            None,
        );
        prop_assert_ne!(bad.code, 0, "{}", bad.out);

        // 被忽略的文件挡在主干新增文件的位置上。
        let w_add = lab.connect("wadd");
        let w_ign = lab.connect("wign");
        lab.write(&w_ign, ".gitignore", "secret.log\n");
        let keep_secret = format!("precious-{body}\n");
        lab.write(&w_ign, "secret.log", &keep_secret);

        lab.write(&w_add, "secret.log", "from-main\n");
        prop_assert_eq!(&lab.ok(&w_add, &["land"])["entry"]["state"], "landed");
        lab.settle();

        let r = lab.run(&w_ign, &["sync"], &[("AIGIT_NO_RUNNER", "1")], None);
        prop_assert_ne!(r.code, 0, "{}", r.out);
        prop_assert_eq!(&r.json["error"], "changed", "{}", r.json);
        prop_assert!(
            r.json["data"]["ignored"].to_string().contains("secret.log"),
            "names the ignored file: {}",
            r.json
        );
        prop_assert_eq!(lab.read(&w_ign, "secret.log"), keep_secret);
    }

    // B13（workdir.md 的名字规则、main-branch.md“没记过这个位置时”“怎么接上”、acceptance #52；
    // 来源：b8db4ad、db932c7、f4b81b1、3c2cc43 #2）：
    // 1. 名字第一段是保留词时 connect 拒绝；
    // 2. 带着 AIGIT_NESTED 的命令报 nested；
    // 3. aigit.main 换到更早提交上的另一个分支，主干不退回；
    // 4. 再跑 aigit init：只是自家的旧钩子换成新的（upgraded）；aigit.mainHookChained 记着串联了
    //    原钩子的，原样留着（existing）。
    #[test]
    fn b13_connect_names_mirror_branch_switch_nested_and_hook_upgrade(
        reserved in prop::sample::select(vec!["main", "v", "cand", "abandoned"]),
        suffix in "[a-z0-9]{1,5}",
        other_branch in "[a-z]{3,7}",
        chained in any::<bool>(),
    ) {
        prop_assume!(other_branch != "main");
        run_b13(reserved, &suffix, &other_branch, chained)?;
    }

    // B15（docs/plugins/commands.md、docs/core/plugins.md“从哪里开始”；来源：2a42643 M11、
    // 6efd9e0、2b8ce21）：`aigit --json <插件> …` 把 `--json` 交给插件，`--` 之前恰好一个；
    // 新登记的 on-event 插件只收登记之后的事件，序号只增。
    #[test]
    fn b15_plugin_json_forwarding_and_event_registration_boundary(
        pre_args in prop::collection::vec("[a-z]{2,5}", 0..=3),
        has_json_before in any::<bool>(),
        has_dashdash_json in any::<bool>(),
        pre_events in 1usize..=3,
        post_events in 1usize..=3,
    ) {
        let lab = Lab::new("prop-b15");
        lab.plugin("echoargs", "printf '%s\\n' \"$@\"");

        // Lab::run 本身就写 `aigit --json …`。
        let mut args: Vec<String> = vec!["echoargs".into()];
        if has_json_before {
            args.push("--json".into());
        }
        args.extend(pre_args.iter().cloned());
        if has_dashdash_json {
            args.push("--".into());
            args.push("--json".into());
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let r = lab.run(&lab.repo(), &arg_refs, &[], None);
        prop_assert_eq!(r.code, 0, "stderr={}", r.err);
        let got: Vec<&str> = r.out.lines().collect();
        let before_dd: Vec<&str> = got.iter().copied().take_while(|a| *a != "--").collect();
        let json_count = before_dd.iter().filter(|a| **a == "--json").count();
        prop_assert_eq!(
            json_count,
            1,
            "expected exactly one --json before --, got args: {:?}",
            got
        );
        let others: Vec<&str> = before_dd.iter().copied().filter(|a| *a != "--json").collect();
        prop_assert_eq!(others, pre_args.iter().map(String::as_str).collect::<Vec<_>>());

        let w = lab.connect("w1");
        for i in 0..pre_events {
            lab.set_line(&w, "f.txt", i + 1, &format!("pre-{i}"));
            lab.quiet(&w, &["publish"]);
        }
        let watermark = lab
            .events()
            .last()
            .and_then(|e| e["seq"].as_i64())
            .unwrap_or(0);

        let log_file = lab.root.join("ev.log");
        lab.plugin(
            "watch",
            &format!("cat >> \"{}\"", log_file.to_string_lossy()),
        );
        lab.name_plugin("aigit.onEvent", "watch");
        lab.ok(&lab.repo(), &["plugin", "run"]);

        for i in 0..post_events {
            lab.set_line(&w, "f.txt", i + 5, &format!("post-{i}"));
            lab.quiet(&w, &["publish"]);
        }
        lab.ok(&lab.repo(), &["plugin", "run"]);

        let text = fs::read_to_string(&log_file).unwrap_or_default();
        let seqs: Vec<i64> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()["seq"].as_i64().unwrap())
            .collect();
        prop_assert!(!seqs.is_empty(), "plugin must receive post-registration events");
        for win in seqs.windows(2) {
            prop_assert!(win[0] < win[1], "event seqs must be strictly increasing: {seqs:?}");
        }
        prop_assert!(
            seqs[0] > watermark,
            "plugin received pre-registration event {} <= {watermark}",
            seqs[0]
        );
    }

    // B25（not-doing.md“输出接在管道上时不等后台程序”；来源：7f8a230）：后台拉起的 on-event
    // 插件还没做完，前台命令接在管道上的输出照样读到头、命令先返回。插件停在门控文件上，
    // 不靠睡固定时间；截止时间只防卡死。
    #[test]
    fn b25_background_plugin_does_not_block_piped_stdout(
        text in "[a-z]{3,8}",
    ) {
        let lab = Lab::new("prop-b25");
        let reached = lab.root.join("reached");
        let go = lab.root.join("go");
        lab.plugin(
            "slowpoke",
            &format!(
                "cat >/dev/null; : > \"{}\"; while [ ! -e \"{}\" ]; do sleep 0.05; done",
                reached.display(),
                go.display()
            ),
        );
        lab.name_plugin("aigit.onEvent", "slowpoke");
        let w = lab.connect("w1");
        lab.set_line(&w, "f.txt", 2, &text);

        // 命令在另一个线程里跑：它要是等插件，读输出就停在那里。
        let (tx, rx) = mpsc::channel();
        let (piped_out_ended_first, r) = std::thread::scope(|s| {
            s.spawn(|| {
                let _ = tx.send(lab.run(&w, &["publish"], &[], None));
            });
            let done = rx.recv_timeout(WAIT_LIMIT);
            let first = done.is_ok();
            // 插件确实被拉起来过，而且这时它还停着（go 还没有）。
            lab.wait_until("the background plugin to start", || reached.exists());
            fs::write(&go, "").unwrap();
            (first, done.unwrap_or_else(|_| rx.recv().unwrap()))
        });
        prop_assert!(
            piped_out_ended_first,
            "publish waited on the background plugin's pipe"
        );
        prop_assert_eq!(r.code, 0, "{} {}", r.out, r.err);
    }
}

fn run_b13(
    reserved: &str,
    suffix: &str,
    other_branch: &str,
    chained: bool,
) -> Result<(), TestCaseError> {
    let lab = Lab::new("prop-b13");
    let repo = lab.repo();

    let bad_name = lab.run(
        &repo,
        &[
            "connect",
            lab.root.join("d").to_str().unwrap(),
            "--name",
            &format!("{reserved}/{suffix}"),
        ],
        &[],
        None,
    );
    prop_assert_ne!(bad_name.code, 0, "{}", bad_name.out);
    prop_assert!(
        !lab.root.join("d").exists(),
        "nothing made for a refused name"
    );

    let nested = lab.run(&repo, &["status"], &[("AIGIT_NESTED", "1")], None);
    prop_assert_ne!(nested.code, 0);
    prop_assert_eq!(&nested.json["error"], "nested");

    let start_main = lab.main();
    lab.git(&repo, &["branch", other_branch, &start_main]);
    let w = lab.connect("w1");
    let old_line = lab.line(&w, "f.txt", 2);
    let edited = format!("{old_line}-{suffix}");
    prop_assert_ne!(&edited, &old_line);
    lab.set_line(&w, "f.txt", 2, &edited);
    prop_assert_eq!(&lab.ok(&w, &["land"])["entry"]["state"], "landed");
    lab.settle();
    let advanced_main = lab.main();
    prop_assert_ne!(&advanced_main, &start_main);

    lab.git(&repo, &["config", "aigit.main", other_branch]);
    lab.ok(&repo, &["status"]);
    prop_assert_eq!(
        lab.main(),
        advanced_main,
        "switching aigit.main to an older branch must not move refs/aigit/main back"
    );

    // 串不串联由 aigit.mainHookChained 说了算，不看钩子正文。
    let hook_path = repo.join(".git").join("hooks").join("post-commit");
    let script = "#!/bin/sh\n# aigit-main-hook\n# old version\nexit 0\n";
    fs::write(&hook_path, script).unwrap();
    let said = if chained { "post-commit" } else { "none" };
    lab.git(&repo, &["config", "aigit.mainHookChained", said]);
    if chained {
        fs::write(
            hook_path.with_file_name("post-commit.aigit-orig"),
            "#!/bin/sh\nexit 0\n",
        )
        .unwrap();
    }
    let reinit = lab.ok(&repo, &["init"]);
    prop_assert_eq!(&reinit["main_hook"]["state"], "upgraded", "{}", reinit);
    let upgraded = fs::read_to_string(&hook_path).unwrap();
    prop_assert_eq!(upgraded.contains("post-commit.aigit-orig"), chained);
    Ok(())
}

#[test]
fn b13_regression_suffix_matching_existing_line_still_edits() {
    run_b13("main", "2", "older", false).unwrap();
}
