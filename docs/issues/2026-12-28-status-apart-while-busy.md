---
status: open
area: crates/aigit
seen: 2026-12-28 windows-wsl 4d866bab
---

# 机器忙时 status 把分支冲突报成 apart，测试偶发失败

**现象：** AIGIT_NO_LIB=1 的整套测试里，cli_state_recovery::deleted_cli_db_re_records_branch_note_on_persistent_conflict 失败一次：第一次 status 的 mirror.state 是 apart，应为 conflict，alarm 是 false。同一次运行其余 3316 条通过。

**重现：** 负载约 30 时跑整套碰到一次。同一个测试程序单独跑，带和不带内置 git 库各 12 次，全过。

**影响：** 只影响这一次的显示和这条测试，下一次 status 会重新对齐。主干检查会把它当成新的失败去找来源。

**已知原因：** 还没查实。mirror/state.rs 的 state_at 在没有 branch_note 时按祖先关系报 apart。对齐碰到 branch.lock 或工作目录的锁被占会跳过，不写 branch_note，后台程序正拿着锁时就会这样。mirror 里没有写明这次跳过了。
