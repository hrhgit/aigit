---
status: open
area: aigit-park
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 作者机无法复现时把离线期间已发布的修复当成旧版本

**现象：** 审查卡 80b5a537 在本机两个中心复现，重连后反复得到 author_version_required。

**重现：** 甲停下乙的提交，乙离线期间修好并发布。让乙的编译环境无法复现原错。乙重连，主干再前进一步。

**影响：** 作者需要额外发布一版才能继续。

**已知原因：** multi::prepare 在接收时用当时的作者版本作比较起点，restore::reconcile 检查的正是这个版本有没有变化。
