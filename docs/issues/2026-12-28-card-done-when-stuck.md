---
status: fixed
area: aigit-card
seen: 2026-12-28 windows-wsl e4f96277
---

# 任务卡没做成也只能写 done，等它的卡会自动开工

**现象：** 2026-12-28 任务卡 24576e68 卡在设计的一步，agent 照提示运行 aigit card done 写下“停在第 5 步”。卡变成 done，等它的 8b8f639b、f83a098f、0871972b 当场开工，随后 24a82a95 也开工，其中三张停在同一个缺口上。

**重现：** 发两张卡，后一张 --after 前一张。前一张的 agent 用 aigit card done 写下没做成的结果，后一张照样开工。

**影响：** 后面的卡白跑一遍，还各自往同一份设计稿里写同一件事。绕过办法：在卡的边界里写明做不成时运行 aigit card stop，不写 done。

**已知原因：** aigit card done 只有做完这一种含义，failed 只由派工程序在起不来时写。

**处理：** 做不下去时用 card stop --blocked 记为 paused/blocked。只有 closed/done 才放行后续卡，派工核对状态后收场。
