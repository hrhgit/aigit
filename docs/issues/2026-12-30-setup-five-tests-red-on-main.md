---
status: open
area: aigit-setup
seen: 2026-12-30 claude-code-dev 3c9872dc
seen: 2026-12-31 ruihuas-MacBook-Air.local 978684e8
---

# aigit-setup 有五条集成测试在主干上稳定失败

**现象：** `program_refresh` 三条（cross_dir_upgrade、failed_refresh、own_install_dir）断言 `aigit.setup.registered` 指向本次安装目录，实际没有指过去。`recovery::repair_clears_broken_local_standard_program_but_still_refuses_custom_wrapper` 在修复后的 `setup --check` 返回 1（recovery.rs:297）。`settings_plugins::two_machines_follow_one_repository_and_see_each_other` 等测试机设置传到两台时超时，主干副本停在 `["v1:publish", ""]`。

**重现：** `cargo test -p aigit-setup --test all -- program_refresh:: recovery::repair_clears settings_plugins::two_machines`。Linux，主干 3c9872dc 的干净副本上五条都失败。

**影响：** 升级刷新、修复和两机同步设置出问题时，测试看不出来。

**已知原因：** 前四条没查。两机那条 2026-12-30 看过一次现场：两台的 `aigit-test.runner` 都已换好，`aigit test status` 分别是 `publishing` 和 `waiting`，但本机都没有 `aigit-multi.fact.test`，第一台已经测完那个提交。推测是同一次落地同时叫醒 `aigit-test` 和 `aigit-setup`，前者那一轮跑完时新设置还没生效，之后没人再叫它换登记。真机上有后台底座每分钟补叫，测试里没有，所以一直等到超时。单独跑也失败，不是负载问题。
