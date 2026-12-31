---
status: fixed
area: aigit-card
seen: 2026-12-30 claude-code-dev bd7751f8
---

# 想给已派出的卡换模型，命令帮助和报错都没说怎么做

**现象：** 卡派到别的机器后想换模型。card edit 报“任务卡正在别的机器上做，只能在那边修改”，没有下一步。实际可以 card stop 再 card continue --model，但 continue 的说明只有“让停着的或没做成的卡在原来的会话里接着做”，--model、--effort 后面没有说明。new、edit 里不少参数也没有说明。

**重现：** aigit card continue --help、aigit card new --help。对已被别的机器接走的卡运行 aigit card edit <卡号> --model <模型>。

**影响：** 会误以为只能停掉重发，丢掉卡上的记录，或者发出重复的卡。

**已知原因：** 参数缺少说明文字，报错在 aigit-plus/aigit-card/src/main.rs。1a2c1abb 起可以跨机修改，要核对派工中的卡换模型后会不会真的用新模型。

**修复（2026-12-31）：** 任务卡迁到 Go 时已经补上：各参数都有说明，对已开工的卡改模型会给出可直接运行的 `card move` 和 `card continue --model` 命令。这次核对了帮助和报错，没有再改。
