---
status: open
area: aigit
seen: 2026-12-31 claude-code-dev a3c0940a
---

# 两条测试受时刻和优先级影响，偶尔失败

**现象：** 整组运行时失败，单独跑通过。kernel_main::rewritten_main_is_read_again 断言新提交和原提交不同，实际相同。aigit-test 的 scheduling::a_command_and_all_its_children_follow_the_lowered_outer_test 报 renice: Permission denied。

**重现：** 整组运行 cargo test -p aigit --test main_recovery，或把 cargo test -p aigit-test 放在已经跑了很久的 aigit test exec 里。

**影响：** 整组结果偶尔多一条红，要单独复跑才能排除。

**已知原因：** 前一条用相同的树、父提交和说明重造提交，和原提交落在同一秒时提交号就相同。后一条把优先级设成 7，外层测试跑得久已被降到更低，普通用户不能再调高。
