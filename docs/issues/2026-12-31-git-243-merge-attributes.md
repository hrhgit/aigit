---
status: fixed
area: aigit
seen: 2026-12-31 claude-code-dev ed135a7a
---

# 在 git 2.43 上合并遇到指定了合并方式的文件会报错，另有八条测试稳定失败

**现象：** 文档和程序都说支持 git 2.43 以上。在 2.43.0 上，冲突文件带 merge 属性时，aigit merge 报“读不了合并属性：fatal: this operation must be run in a work tree”，拿不到真正的冲突清单或合并程序的错误。主干 a3c0940a 上还有这些测试每次都失败：

- aigit-core 的 prop_merge_batch
- aigit 的 ux_cli_fixes::item2_3_4、conflict_review::s2_pairwise、kernel_conflicts::merge::merge_works_across_git_versions、prop_conflict_oracle、prop_main_and_merge::b06，以及 kernel_merge_rules::idle_driver 的 a_file_marked_unmergeable 和 a_missing_driver

同一台机器只把 git 换成 2.56.1，以上全部通过。

**重现：** 在 git 2.43 的机器上运行 cargo test -p aigit --test kernel_and_queue idle_driver 和 cargo test -p aigit-core --test all prop_merge_batch

**影响：** 用旧 git 又给文件指定了合并方式的人，合并时只看到一句看不懂的 git 报错。diff3 冲突标记里的基线提交号是临时的，在仓库里没有意义。装 2.45 以上的 git 可以绕过。Ubuntu 24.04 自带的正是 2.43。

**已知原因：** crates/aigit-core/src/git/merge_verify.rs 的 driven 用 git --bare check-attr 读属性，2.43 仍要求有工作目录，14a557c7c 引入。prop_merge_batch 的对照命令把树直接交给 git merge-tree，2.45 之前只收提交。其余几条没有逐条查，只核对了换 git 后通过。可以修好 2.43，也可以把最低版本提到 2.45，后者还能删掉 merge.rs 里为旧版写的绕路。

**修复：** 最低版本提到 git 2.45，低于它时合并直接报需要的版本，为旧版包临时提交的退路已删。
