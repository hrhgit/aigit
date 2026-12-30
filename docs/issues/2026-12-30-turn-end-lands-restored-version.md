---
status: fixed
area: aigit-agent
seen: 2026-12-30 claude-code-dev b216d3e4
---

# 文件已经还原，回合结束仍把还原前记下的半成品版本落上主干

**现象：** 2026-12-30 07:45:07 记下改到一半的版本 c5ea4eb6，07:45:22 agent 用 git apply -R 还原了文件，07:45:32 回合结束却把 c5ea4eb6 落成 b216d3e4。当时的会话说这份代码还编不过。07:52:12 下一次回合结束落了 408ee31e 才恢复，中间约 7 分钟。

**重现：** 临时仓库里用 aigit-agent-claude hook 依次送事件：开一个后台 Bash 任务；另一个目录落地一次，让主干前进；本目录改 a.txt 并送 PostToolUse；用 git apply -R 还原并送 PostToolUse；送 Stop。主干的 a.txt 是半成品，目录里是还原后的内容。只有后台任务或只有主干前进时都不出现，改动会正常关闭。

**影响：** agent 特意撤下的半成品照样进主干，还会同步到别的机器，违反“信真实文件”。绕过：还原后先看 aigit status，或等后台任务结束再还原。

**已知原因：** 已从代码确认。`crates/aigit/src/workdir/publish.rs` 的 `WorkDir::publish` 遇到内容等于基线就直接返回，不记新版本，没考虑这个改动已经记过版本。平时目录会先跟上主干，基线等于主干，`publish_only` 会经 `reached_main` 关闭改动，所以看不出来。后台任务占着目录、主干又已前进时，基线落后于主干，走不到关闭那步，半成品一直算最新版本，回合结束就把它落了。

**为什么没拦住：** `b216d3e4` 删了 `decide()` 的一个参数，`inuse_tests.rs` 仍按原来的个数传，测试程序编不过。agent 没在这一版上跑过检查，所以没有失败记录可挡。本仓库没设 `aigit.preLand`，`aigit-park` 在本机没登记。本机快检也没测到这一版，下一次测的是 `408ee31e`，08:07 才出结果。

**修复：** 2026-12-30，目录还没跟上主干时，文件还原到基线也会关闭改动，旧版本不再落地。用例 `workdir_close::publish_ends_a_change_taken_back_while_held_behind_main`。
