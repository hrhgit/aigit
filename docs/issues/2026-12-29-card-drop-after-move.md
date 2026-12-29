---
status: fixed
area: aigit-card
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# 换过机器的卡，发卡机放弃后接手机仍在做

**现象：** 甲派给乙，丙接手后甲运行 card drop，返回成功，甲的卡为 closed/dropped。三台机器各同步三轮后，丙的卡仍是 active。

**重现：** 临时仓库三机照上述顺序执行。每次都出现。

**影响：** 已经放弃的任务继续改代码并可能落地。绕过办法：在接手机上运行 card stop 或 card drop。

**已知原因：** actions::route 会把 stop、continue、move 转给当前执行机，drop 不在其中，只写本机。assign::obey 又只认 generation 相同、由发卡机直接派来的卡，换过一次就对不上。

**修复：** 将派工卡的 `stop`、`continue`、`move`、`drop` 统一经 `actions::route` 和 `relay` 发给当前执行机，移除 `assign::obey`；发卡机与旧执行机的记录只跟随显示，不再自行改状态。
