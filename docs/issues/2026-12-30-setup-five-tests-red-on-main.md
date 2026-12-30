---
status: open
area: aigit-setup
seen: 2026-12-30 claude-code-dev 3c9872dc
---

# aigit-setup 有五条集成测试在主干上稳定失败

**现象：** `program_refresh` 三条（cross_dir_upgrade、failed_refresh、own_install_dir）断言 `aigit.setup.registered` 指向本次安装目录，实际没有指过去。`recovery::repair_clears_broken_local_standard_program_but_still_refuses_custom_wrapper` 在修复后的 `setup --check` 返回 1（recovery.rs:297）。`settings_plugins::two_machines_follow_one_repository_and_see_each_other` 等测试机设置传到两台时超时，主干副本停在 `["v1:publish", ""]`。

**重现：** `cargo test -p aigit-setup --test all -- program_refresh:: recovery::repair_clears settings_plugins::two_machines`。Linux，主干 3c9872dc 的干净副本上五条都失败。

**影响：** 升级刷新、修复和两机同步设置出问题时，测试看不出来。

**已知原因：** 没查。两机那条当时机器负载在 10 以上，也可能是等待时间不够。
