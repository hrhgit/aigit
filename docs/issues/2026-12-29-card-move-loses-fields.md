---
status: fixed
area: aigit-card
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# 换机时丢掉继续时补充的话和自动修复的编号

**现象：** 一、card continue --say 只改文档，随后 card move，接手机的 order.say 为空，交接记录里也没有这句话。二、带 aigit-test:repair 编号的卡换机后，接手机的 message 为空。

**重现：** 临时仓库三机。第一种在继续之后、重新开工之前换机。第二种直接在卡文件里写入 message 再换机。两种每次都出现。

**影响：** 接手的 agent 看不到最新要求。修复卡换机后会被当成普通卡，读代码判断不再有时限和落地前复验，这一步没有实跑。

**已知原因：** handoff::pass 调用 resume(None) 清掉补充的话。assign::adopt 用 Card::queue 新建一张再逐项抄，漏了 message。

**修复：** `handoff::pass` 保留 `order.say`（暂停等待旧进程退出期间亦先保存再还原）；`assign::adopt` 改用 `Card::adopt_for_local` 整卡克隆保留全部内容（含 `order.say`、`message`、原 `published` 与计划字段），只重设执行目录、会话、日志等本机字段。
