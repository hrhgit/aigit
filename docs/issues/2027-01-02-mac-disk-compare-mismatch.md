---
status: open
area: aigit-disk
seen: 2027-01-02 ruihuas-MacBook-Air.local b6d5eb363 + f15eaa1c 对账试验版
---

# Mac 对账时原地改写一份文件后曾有一层目录与完整计量不同

**现象：** 在独立 APFS 映像中运行 fixed 组，前 17 轮成功，第 18 轮报告 difference.kind=directory，路径后缀 src/5，命令失败，没有发布新账。发生时只输出了首差位置。

**重现：** 见 docs/plan-native/cleanup-incremental-mac.md 的 fixed 组。建 128 个目录，每个写 512 份小文件，6 次不改动，随后每次原地改一份文件，交替改写被忽略的 target/work。首次第 6 轮编辑触发，增加诊断后两次完整复跑和逐目录改写 128 次均未重现。

**影响：** 不能只凭 Mac 变化记录更新项目可用余额或决定删除。保留完整扫描，记录 --json 输出，停止写入后核对并用 compare --rebuild 重建可读的记录。

**已知原因：** 未确定。首差缺少两边的字节、身份与重读依据，无法区分变化通知与计量时序。现已补出这些字段。请求整个起始历史块曾使小样本每轮都重读，尚无证据说明能消除此差异。
