---
status: fixed
area: aigit-park
seen: 2026-12-29 ruihuas-MacBook-Air.local 1e7e6abe
---

# 自动补记的未完成文件随停放修复一起进入主干

**现象：** 在隔离仓库里，作者目录仍被占住。后台核对得到 recorded-by=backfill、who.agent=null，随后 park _reconcile 返回 unparked。直接从主干提交读到 unfinished.txt 的内容 work in progress。

**重现：** 沿用 aigit-park/tests/scenarios.rs 的 Lab。作者落下 BAD，执行快检、启用停放并核对。把作者目录的 api.txt 写成 FIXED，另建 unfinished.txt。仅在测试仓库设 aigit.recordAfter=1，每隔一秒执行一次 queue run，共两次。确认补记标签后执行 park _reconcile，检查 refs/aigit/main 的文件。期间作者没有提交或主动发布修复。

**影响：** 后台保存草稿就可能改变共同主干，影响所有跟进目录。

**已知原因：** work::versions 只读取提交和基线，选取所有已连接且最新版本未落地的改动。resolution::participants 以作者目录或接手目录确定参与者，restore::reconcile 在检查通过后把补记版本的整份改动放回。

**处理：** 放回和重放候选前核对每份参与版本的补记标签，等待明确发布。复现原场景后验证草稿留在目录，移走未完成文件并发布后正常放回。
