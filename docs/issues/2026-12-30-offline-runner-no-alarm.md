---
status: open
area: aigit-test
seen: 2026-12-30 claude-code-dev 47c19a94
---

# 指定的主干测试机离线后没人测主干，也没有警报

**现象：** aigit-test.runner 指向 windows-wsl（76291030），它最后一次发布现状是 2026-12-28 21:32 UTC。到 12-30 11:45 约 38 小时，本机 aigit test status 只写“等待当前主干的测试结论”，alarms 是空的，上次测过和上次通过都是“无”。

**重现：** 两台机器共用一个仓库，aigit-test.runner 设成其中一台，让它停掉，在另一台继续落地，看 aigit test status 和 aigit status。这一步还没在临时仓库里试过。

**影响：** 整套测试没人跑，坏的落地只靠各机的快检发现，等于没有主干测试。绕过：把 aigit-test.runner 改成在线的机器，或去掉它让各机自己测。

**已知原因：** 接收机把“还没收到”一律当成等待，没有看运行机多久没出现。还没看代码确认。
