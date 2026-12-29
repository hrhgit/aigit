---
status: fixed
area: aigit-card
seen: 2026-12-29 ruihuas-MacBook-Air.local f8cc0fd3
---

# 缺少会话标识的落地被算到同目录已经结束的旧卡

**现象：** 在 26a19069 开卡后完成 f8cc0fd3，卡的结果里已写提交号。收卡后查询，26a19069 的 landed 为空，card ls --all 却把这次落地列到了已结束的 93de4da6。

**重现：** 同一目录有已结束的无会话卡和正在做的具名会话卡。通过普通命令落地，使版本的 who.agent 为空。对照 aigit show 的 all_versions 和 aigit card ls --all 的 landed。

**影响：** 任务卡的文件清单和落地归属可能错误。本次 Git 主干内容已核对。

**已知原因：** 本次版本 5c114cb9 的 who.agent 为空。Card::owns 对具名卡要求会话匹配，无会话卡按目录匹配。History::closes 按请求记录推算结束时间，旧卡仍可能参与匹配。

**处理：** 版本与落地归属统一在一处计算。没有会话标识的版本，同目录只有一张开着的卡时归它，分不清时不归任何卡，不能算到已结束的旧卡；写完结果后同一轮才落地的仍归原卡。
