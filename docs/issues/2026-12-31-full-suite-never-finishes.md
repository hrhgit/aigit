---
status: open
area: aigit-test
seen: 2026-12-31 claude-code-dev 2824ffa6
---

# 主干整套测试在 30 分钟时限内跑不完，一直没有结论

**现象：** Mac 上对主干 5af1a69e 跑整套测试，Rust 那块 4119 条在 1800 秒处被切断，编译用 3 分 45 秒，只轮到约 1340 条，结果是 not_tested。2026-12-30 对 15ca18fe 的一次也在同一时限超时。

**重现：** aigit test run --on <测试机>，机器同时有别的 agent 在编译。aigit test log z8W6Bm3Atn9sYBZJZBRuHrnpuYKNbfLu 可看这次的输出。

**影响：** aigit test status 的上次测过和上次通过都是无，主干坏了没有自动结论。要靠人分包补跑。被切断时已经失败的测试也没有进 failed_tests，得翻日志。

**已知原因：** aigit-test.timeout 默认 1800 秒，block.nextest 把整个工作区放在一条命令里。没有单独量过机器空闲时要多久。

**处理：** 单条测试限 10 分钟，在 .config/nextest.toml。整条命令放宽到 2 小时，在 .aigit/config。

**放宽后又跑一轮：** 2026-12-31 在 Mac 上测主干 79455e74（`aigit test run` 编号 KoBDOc0X4WbfbAYA35fry7z7S17GS4Hq）。Go 那块通过。Rust 那块第一遍约 84 分钟跑完，失败 26 条，原来“第一遍跑不完”的问题没再出现。

**剩下的问题：** 第一遍之后开始追查是哪次落地弄坏的，约 45 分钟里只查了 2 条，到总时限被中断，整轮结果记成 interrupted，没有结论。`compiler_hint::changed_build_configuration_prevents_hint` 往回重跑了 66 个提交，全都失败，它早就坏了，见 [agent-build-config-hint](2026-12-29-agent-build-config-hint.md)。其余 24 条一次也没单独重跑，分不清是真坏还是机器忙。

**可以考虑的改法：** 第一遍跑完就先记下结论，追查另算时限。追查前先把失败的各单独重跑一次。没有通过记录可对照时，不逐个提交往回查。
