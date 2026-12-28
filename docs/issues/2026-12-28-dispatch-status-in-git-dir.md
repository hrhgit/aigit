---
status: fixed
area: aigit-dispatch
seen: 2026-12-28 windows-wsl 27e485a8
---

# 从 .git 目录里问派工的情况会报错

**现象：** 后台每十分钟问一遍各插件，`aigit dispatch status --json` 回答 `not_a_worktree`（请在工作目录中运行）。同样从 `.git` 目录里问，card、test、disk、agent、multi、setup 都能答。

**重现：** 在 `/srv/aigit/.git` 里运行 `aigit dispatch status --json`，每次都这样。在工作目录里运行正常。

**影响：** 后台看不到派工的警报，自动收集也会一直把它当成答不上的插件。重启后中断的派工不会自动续上，排着的卡也不能靠后台定时核对开工。`aigit status` 在工作目录里问，不受影响。

**已知原因：** `status` 和 `slot.rs` 都调用 `aigit card ls`。后台在公共 Git 目录运行 `aigit card _tick`，派工进程沿用这个目录。`aigit-card` 原先要求 `ls`、`show`、`start`、`end` 都在工作目录里运行，派工进程读卡时就报 `not_a_worktree`。

**处理：** aigit-card 只在新开卡、请求开头和省略卡号的修改时要求工作目录。公共 Git 目录中可以查卡和按卡号操作，不推断当前会话。

**验证：** 在临时仓库中杀掉派工进程，等 agent 退出后从公共 Git 目录运行 `aigit card _tick`。修复前卡一直开着，修复后原会话在原目录续跑到 `done`。同一入口也能启动排队的卡，`aigit dispatch status --json` 返回 `ok: true`。
