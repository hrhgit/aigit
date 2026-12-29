---
status: open
area: aigit-dispatch
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 停放复验较慢时修复已放回而原派修卡仍显示失败

**现象：** 审查卡 05aa8169 复现，修复进入主干后 repair-check 返回 fixed，原卡为 failed。

**重现：** 接手人 park join 后发布正确版本并正常退出。让放回复验等到派工重试用尽，再放行复验。

**影响：** 派工重复提示普通落地，最终留下错误的失败记录。

**已知原因：** 派工收尾先看目录有无未落地版本，仍有版本时走普通重试。repair-close 结清修复时没有同步更正派修卡。
