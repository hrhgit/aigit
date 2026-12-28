---
status: open
area: aigit-bigfile
seen: 2026-12-28 windows-wsl f1af7df9
---

# 拆分提醒的测试在机器很忙时偶尔失败

**现象：** remind::older_base_edit_does_not_clear_split_until_main_drops 失败一次：主干降回上限以内后，只看到 1 次调用，应有 2 次。单独重跑整组 51 个全过。

**重现：** 六组测试同时跑时出现一次，之后没有再现。

**影响：** 全仓测试会偶尔变红，重跑能过。
