---
status: fixed
area: aigit-dispatch
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# agent 没写结果就正常退出，卡算做完并放行后续卡

**现象：** 模拟宿主只输出“缺权限，没法做”就以 0 退出。卡变成 closed/done，result 为空，没有落地。等它的卡随即开工并做完。

**重现：** 发两张派工卡，后一张 --after 前一张，前一张的 agent 不运行 card done 也不运行 card stop。每次都出现。

**影响：** 没做成的任务放行后续卡。card-done-when-stuck 修的是写了结果的情形，这里是没写。

**已知原因：** run::work 只看退出码和目录是否干净就算完成。现行文档写明没写结果时用最后一句话顶上，改之前要先定这种情形算什么。

**处理：** 派工的 agent 正常退出却没写结果时，通过 `card end --blocked` 记为 paused/blocked，不放行后续卡，把最后一句话写进原因，并同步更新文档。
