---
status: open
area: aigit-test
seen: 2026-12-28 windows-wsl bc8dca1ad
---

# 停着时别处又编译失败，修好的落地放不回去

**现象：** 作者修好了自己的编译错误并记下版本，`aigit park status` 仍报“放回以后编译仍没有通过判定”，作者目录继续占着。`parks[0].attempt.problem.data.judge` 里 `new` 为空，原来那条错的判定是 `unknown`。

**重现：** 三个互不依赖的 crate。先落一个新文件，再落一处对它的使用。甲落下弄坏 crate a 的改动，等它停下。运行 `aigit revert` 撤掉那个新文件，crate c 编译失败，撤回按规则不停。甲修好 crate a 并 `publish`。

**影响：** 只要别处的错还在，修好的内容就进不了主干，这和“只被别人的错挡住的改动照常落地”相反。

**已知原因：** `aigit test judge` 从本机失败清单里认键对应哪条错。停下以后主干上没有这条错了，清单里就没有它。整个编译又因为别处的错没通过，只能回答 `unknown`。

**改法：** 见[判定只比提交](../plan-native/park.md#判定只比提交)，由任务卡 `a81d0d98` 做。
