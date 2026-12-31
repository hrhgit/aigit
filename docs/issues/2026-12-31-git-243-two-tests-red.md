---
status: open
area: aigit
seen: 2026-12-31 claude-code-dev ed135a7a
---

# 在 git 2.43 上有两条合并测试稳定失败

**现象：** Linux 机器装的是 git 2.43.0，主干 5af1a69e 上两条测试每次都失败。prop_merge_batch::batched_merges_match_one_git_merge_tree_each 报合并结果和对照不一致。ux_cli_fixes::item2_3_4_merge_markers_labels_disk_check_and_dedup 要求冲突标记的基线写成 base (提交号)，实际写的是一个临时提交号，如 9fa5a1e。

**重现：** 在 git 2.43 或 2.44 的机器上运行 cargo test -p aigit-core --test all prop_merge_batch 和 cargo test -p aigit --test cli_plugins item2_3_4

**影响：** 这台机器上这两组测试总是红的，容易盖住真的失败。用户用旧 git 时，diff3 冲突标记里的基线提交号在仓库里没有意义。合并内容没有发现错误。

**已知原因：** 第一条是测试的对照命令直接把树交给 git merge-tree，2.45 之前只收提交，手动运行报 expected commit type。内核自己在 crates/aigit-core/src/git/merge.rs 里先把树包成临时提交，所以能合并。第二条推测是同一处临时提交的号被写进了标记，没有换新版 git 核对。
