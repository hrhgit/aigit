---
status: open
area: aigit-park
seen: 2026-12-29 ruihuas-MacBook-Air.local ea0b6683
---

# 原适配目录移除后新目录交回的版本无法放回

**现象：** 审查卡 1ab0736a 复现，两处适配合起来能编过，waiting 仍列着已移除的目录。

**重现：** 停下一次需要两处适配的升级。移除第二个目录后让新目录执行 park join，修改第二处并发布，第一处照常交回。

**影响：** 升级一直停在旧接口。

**已知原因：** restore::prepare 按 upgrade.targets 中的原目录查分配的文件，只有同一路径的接手版本才能消掉等待项。
