---
status: open
area: aigit-dispatch
seen: 2026-12-28 windows-wsl 27e485a8
---

# 从 .git 目录里问派工的情况会报错

**现象：** 后台每十分钟问一遍各插件，`aigit dispatch status --json` 回答 `not_a_worktree`（请在工作目录中运行）。同样从 `.git` 目录里问，card、test、disk、agent、multi、setup 都能答。

**重现：** 在 `/srv/aigit/.git` 里运行 `aigit dispatch status --json`，每次都这样。在工作目录里运行正常。

**影响：** 后台看不到派工的警报，自动收集也会一直把它当成答不上的插件。`aigit status` 在工作目录里问，不受影响。

**已知原因：** `status` 调了 `aigit card ls`，它要求在工作目录里（`aigit-plus/aigit-card/src/main.rs` 的 `not_a_worktree`）。`slot.rs` 也这样调，会不会影响派工没查。
