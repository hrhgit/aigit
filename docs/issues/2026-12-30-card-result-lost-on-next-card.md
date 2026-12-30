---
status: fixed
area: aigit-card
seen: 2026-12-30 claude-code-dev 466aa080
---

# 写完结果、卡还没自动关上就开新卡，写好的结果会丢

**现象：** 任务卡 7a5bc84c 先 `card done --result …`，回答是“结果已记下，落到主干后自动结束”，卡仍是 active。接着同一会话 `card new`，旧卡变成 closed/replaced，卡文件里 result 是 null，show 改用会话最后一句回复顶上（result_from: reply）。

**重现：** 同一会话：done 之后卡还是 active 时马上开新卡。写新卡的代码固定用空结果收旧卡，见 aigit-plus/aigit-card/src/create.rs 的 previous.finish(Close::Replaced, None, …)。

**影响：** 做完的卡看着像没做完就被换掉，结果、教训和没做完的事都丢了，等它的后续卡也会被暂停。暂时只能等卡关上再开新卡。

**已知原因：** 丢结果的原因已确认：替换时没管旧卡有没有写过结果。当时改动已在主干，卡为什么没立刻关上没查清。猜测是其中一笔落地 145a9669 记在另一个会话名下，核对不出完整交付。

**处理：** 开新卡时不再替换写过结果、只等落地的卡，它的结果、教训和没做完的事都留着，落地后照常关闭。
