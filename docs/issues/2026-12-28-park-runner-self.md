---
status: fixed
area: aigit-park
seen: 2026-12-28 windows-wsl 3ac0a3d2
---

# 停放检查拒绝共享测试运行机

**现象：** 任务卡 `a81d0d98` 的双中心复现中，确定由本机运行共享测试的甲机已有归因明确的编译错误。`aigit test status --json` 报 `shared.state=publishing` 和 `shared.runner=self`，同机的 `aigit park check --json` 报 `problem.reason=remote_runner`。

**重现：** 在启用 `aigit-multi` 的中心运行 `aigit test install --runner self`，配快检并同步一笔可被快检归因的坏落地。执行 `aigit test _fast` 确认失败来源，再运行 `aigit park check --json`。

**影响：** 指定的运行机在核对停放集合之前就退出，跨机停放仍无法开始。

**已知原因：** `aigit-test` 把本机运行机规范为 `self` 后通过 `status` 返回。`aigit-park` 除了检查 `publishing`，还把同一字段和中心的完整机器号比较。已有的 `publishing` 状态足以识别本机运行机。

**处理：** 停下只用共享测试状态 publishing 识别运行机。双中心用 --runner self 验证甲机能停下乙机的落地。
