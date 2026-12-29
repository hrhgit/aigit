---
status: fixed
area: aigit-card
seen: 2026-12-29 ruihuas-MacBook-Air.local 1e7e6abe
---

# 同一任务反复换机时交接记录大小接近每轮翻倍

**现象：** 单独调用交接函数测量同一张卡，原话、回复、文件改动都为空。第 1、5、10、15、16 次生成的 context 长度分别为 108、970、18274、558362、1115506 字节。

**重现：** 在临时仓库用 Card::queue 建一张空派工卡。每次将 plan.on 还原为本机接单状态，保留上轮 handoff，传入空 History 调用 handoff::pass，记录 context.len()。这里测的是交接函数生成的字节数。

**影响：** 内容跟着卡写入多机共享记录，还会放进下一任执行者的提示。连续交接会增加同步、存储和启动开销。

**已知原因：** Transfer.context 是已编码的 JSON 字符串。每一轮把上一轮字符串写进 previous 再编码整份内容，双引号和反斜杠被重复转义。

**修复：** 取消 `Transfer.context` 嵌套编码字符串，改为结构化列表 `Transfer.history: Vec<Record>`，每次换机追加一项，记录大小按换机次数线性增长。
