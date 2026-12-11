//! 内置 git 库（gix）与原生 git 命令行一致性属性测试（B14，docs/core/acceptance.md #25）。
//!
//! 依赖的公开接口：`aigit_core::Git`（对照 `Git::new` 与 `Git::only_git`）。

mod common;

use aigit_core::RefUpdate;
use common::{How, Repo, library_is_off, logged, said};
use proptest::prelude::*;
use std::fs;

#[derive(Clone, Debug)]
enum Step {
    CommitMain(String),
    CommitSide(String),
    MergeSideIntoMain,
    SetConfig(String, String),
}

fn arb_step() -> impl Strategy<Value = Step> {
    prop_oneof![
        "[a-z0-9]{1,8}".prop_map(Step::CommitMain),
        "[a-z0-9]{1,8}".prop_map(Step::CommitSide),
        Just(Step::MergeSideIntoMain),
        ("[a-z]{1,6}", "[a-z0-9_\\-]{1,10}").prop_map(|(k, v)| Step::SetConfig(k, v)),
    ]
}

proptest! {
    #![proptest_config(common::proptest_config(4, 16))]

    // B14：内置 git 库与原生 git 程序一致性（来源：b5c7425、c0de048、b8db4ad）。
    // 不变量：无论随机提交图、合并提交、分支、配置如何变化，开启内置库（确认确实走了库、
    // 读对象/引用/历史不启动 git 子进程）与纯原生 git 的回答必须完全一致，且不会泄漏
    // core.useReplaceRefs 等内部设置。
    #[test]
    fn b14_lib_and_cli_git_parity(
        steps in prop::collection::vec(arb_step(), 2..=6),
        per_wt_config in any::<bool>(),
    ) {
        if library_is_off() {
            return Ok(());
        }
        let repo = Repo::new("prop-parity");
        let base = repo.commit("init");
        repo.git(&["branch", "side", &base]);

        let mut commits = vec![base.clone()];
        let mut config_keys = vec!["core.useReplaceRefs".to_string()];

        for (idx, step) in steps.iter().enumerate() {
            match step {
                Step::CommitMain(msg) => {
                    repo.git(&["checkout", "-q", "main"]);
                    fs::write(repo.dir().join("main.txt"), format!("{idx}-{msg}\n")).unwrap();
                    repo.git(&["add", "-A"]);
                    repo.git(&["commit", "-q", "-m", &format!("m-{idx}-{msg}")]);
                    commits.push(repo.git(&["rev-parse", "HEAD"]));
                }
                Step::CommitSide(msg) => {
                    repo.git(&["checkout", "-q", "side"]);
                    fs::write(repo.dir().join("side.txt"), format!("{idx}-{msg}\n")).unwrap();
                    repo.git(&["add", "-A"]);
                    repo.git(&["commit", "-q", "-m", &format!("s-{idx}-{msg}")]);
                    commits.push(repo.git(&["rev-parse", "HEAD"]));
                }
                Step::MergeSideIntoMain => {
                    repo.git(&["checkout", "-q", "main"]);
                    let _ = repo.git_at(&repo.dir(), &["merge", "-q", "--no-ff", "-m", "merge-side", "side"]);
                    commits.push(repo.git(&["rev-parse", "HEAD"]));
                }
                Step::SetConfig(k, v) => {
                    let full = format!("aigit.prop{k}");
                    repo.git(&["config", &full, v]);
                    config_keys.push(full);
                }
            }
        }
        repo.git(&["checkout", "-q", "main"]);

        if per_wt_config {
            repo.git(&["config", "extensions.worktreeConfig", "true"]);
            repo.git(&["config", "--worktree", "aigit.wtOnly", "yes"]);
            config_keys.push("aigit.wtOnly".to_string());
        }

        let prog = repo.open(How::Program);
        let lib = repo.open(How::Library);

        for c in &commits {
            prop_assert_eq!(said(prog.rev(c)), said(lib.rev(c)));
            prop_assert_eq!(said(prog.tree_of(c)), said(lib.tree_of(c)));
            prop_assert_eq!(
                said(prog.is_ancestor(&base, c)),
                said(lib.is_ancestor(&base, c))
            );
            prop_assert_eq!(
                said(prog.is_first_parent_ancestor(&base, c)),
                said(lib.is_first_parent_ancestor(&base, c))
            );
            prop_assert_eq!(
                said(prog.merge_base(&base, c)),
                said(lib.merge_base(&base, c))
            );
        }
        for name in ["refs/heads/main", "refs/heads/side", "refs/heads/missing"] {
            prop_assert_eq!(said(prog.ref_commit(name)), said(lib.ref_commit(name)));
        }
        let head = commits.last().unwrap();
        prop_assert_eq!(
            logged(prog.log_first_parent(None, head)),
            logged(lib.log_first_parent(None, head))
        );
        prop_assert_eq!(
            logged(prog.log_first_parent(Some(&base), head)),
            logged(lib.log_first_parent(Some(&base), head))
        );
        for c in &commits {
            prop_assert_eq!(
                said(prog.is_first_parent_ancestor(c, head)),
                said(lib.is_first_parent_ancestor(c, head))
            );
            let p_diff = prog.main_diff(c, head).unwrap();
            let l_diff = lib.main_diff(c, head).unwrap();
            prop_assert_eq!(p_diff.rewritten, l_diff.rewritten);
            prop_assert_eq!(p_diff.fork_steps_back, l_diff.fork_steps_back);
            prop_assert_eq!(p_diff.batches.len(), l_diff.batches.len());
        }
        // 确认内置库确实打开并回答了上面的对象/引用/历史问题，而不是静默退回外部 git。
        prop_assert!(
            common::answering(&lib, How::Library),
            "built-in git library did not open"
        );
        prop_assert!(
            common::answering(&prog, How::Program),
            "program handle did not run git"
        );
        prop_assert!(
            lib.started() < prog.started(),
            "library started {} >= program {}",
            lib.started(),
            prog.started()
        );

        for key in &config_keys {
            prop_assert_eq!(said(prog.config(key)), said(lib.config(key)));
            prop_assert_eq!(said(prog.config_all(key)), said(lib.config_all(key)));
        }
        // 打开 git 库时内部关闭 replace refs，但绝不能把未配置的 core.useReplaceRefs 报给调用者。
        prop_assert_eq!(lib.config("core.useReplaceRefs").unwrap(), None);

        let gitdir = repo.dir().join(".git");
        let prog_head = (
            repo.git(&["rev-parse", "HEAD"]),
            repo.git_at(&repo.dir(), &["symbolic-ref", "--quiet", "HEAD"]),
        );
        let lib_head = lib
            .head_in(&gitdir)
            .expect("library must read HEAD in standard repo");
        prop_assert_eq!(lib_head, prog_head);
    }

    // B14（reference-transaction 钩子，docs/core/platforms.md“少启动 git”；来源：c0de048、b8db4ad）。
    // 不变量：仓库里装着不是 aigit 的 reference-transaction 钩子时，经 Git 新建、移动、删除
    // aigit 自己的引用都交给 git 做，钩子每次都被叫到。
    #[test]
    fn b14_reference_transaction_hook_always_runs(
        ref_suffix in "[a-z0-9]{2,10}",
    ) {
        if library_is_off() {
            return Ok(());
        }
        let repo = Repo::new("prop-refhook");
        let c1 = repo.commit("c1");
        let c2 = repo.commit("c2");

        let log_file = repo.root.join("ref-tx.log");
        let hook_path = repo.dir().join(".git").join("hooks").join("reference-transaction");
        fs::create_dir_all(hook_path.parent().unwrap()).unwrap();
        let body = format!(
            "echo \"$1\" >> '{}'\n",
            common::text(&log_file).replace('\\', "/")
        );
        aigit_core::platform::write_shell_script(&hook_path, &body).unwrap();

        let git = repo.open(How::Library);
        let rname = format!("refs/aigit/v/{ref_suffix}");
        let committed = || {
            fs::read_to_string(&log_file)
                .unwrap_or_default()
                .lines()
                .filter(|l| l.trim() == "committed")
                .count()
        };
        // 每一步之后钩子都多收到一次 committed（删除时 git 版本不同可能多叫一次 packed-refs 的）。
        prop_assert_eq!(git.update_ref(&rname, &c1, None, None).unwrap(), RefUpdate::Moved);
        let after_create = committed();
        prop_assert!(after_create >= 1, "hook missed the create");
        prop_assert_eq!(
            git.update_ref(&rname, &c2, Some(&c1), None).unwrap(),
            RefUpdate::Moved
        );
        let after_move = committed();
        prop_assert!(after_move > after_create, "hook missed the move");
        prop_assert_eq!(repo.git(&["rev-parse", &rname]), c2);
        git.delete_ref(&rname);
        prop_assert!(repo.git_at(&repo.dir(), &["rev-parse", "--verify", "-q", &rname]).is_none());
        prop_assert!(committed() > after_move, "hook missed the delete");
    }
}
