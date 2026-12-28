---
status: open
area: aigit-core
seen: 2026-12-28 windows-wsl 30820345c
---

# 停下的普通落地能换成未经编译判定的树

**现象：** 任务卡 `24576e68` 在临时仓库用本次构建的 `aigit` 复现。`enqueue` 接受停下的已判版本并返回 `landed`，主干上的实际树和已判的树不同。前者用 `cc -std=c99 -Werror=implicit-function-declaration -fsyntax-only app.c` 退出 1，提示 `newer` 未声明，后者退出 0。

**重现：** 1. 在临时中心跟踪 `api.h` 和 `app.c`。`api.h` 的 `stable()` 返回常量，`app.c` 包含头文件并调用它。甲落地修改 `api.h`，让 `stable()` 引用未声明的变量，并新增有效的 `newer()`，记此时主干为 H。
2. 用 `git merge-tree` 在 H 上去掉甲的落地，另取目录编译通过。根据停下设计，用 `git commit-tree` 制作父提交为 H 的版本，并通过 `aigit request` 的 `publish` 记下该版本，省略 `dir`。最后一次读取主干仍得到 H。
3. 丙此时执行 `aigit land`，只改 `app.c`，把调用改成 `newer()`。
4. 用 `aigit request` 的普通 `enqueue` 落停下版本，带 `Aigit-Park` 与 `Aigit-Parked` 尾注。传 `expect.main=H` 时返回 `usage`。传 `expect.queue=null` 时返回 `landed`，实际提交的父提交是丙的落地，头文件已恢复且 `app.c` 仍调用 `newer()`。检出该树再编译即可复现。

**影响：** 停下步骤的事后核对仅检查牵连文件。丙只改 `app.c`，集合只有 `api.h`，所以不会再算一轮，主干继续编译失败。放回的普通 `enqueue` 也需要核对实际落地的内容。

**已知原因：** 普通落一版的 `enqueue` 只接受 `expect.queue`。队列会按执行时的主干重新合并版本，入队前读到的主干和版本原来的父提交都不会约束落地时的候选。详见[写请求与 expect](../plugins/kernel-interface/writes.md#enqueue)。
