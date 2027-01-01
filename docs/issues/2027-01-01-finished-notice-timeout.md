---
status: open
area: aigit-test
seen: 2027-01-01 claude-code-dev efe12879
---

# 编译目录很大时，跑完的收尾超过 10 秒被停掉

**现象：** aigit run 跑完 cargo 后提示 aigit-test 没处理好这次通知（finished），10 秒内没有回答，已停掉它。编译目录约 13 GB，2 核 ext4，一次会话里出现两次。

**重现：** 在 target 有 13 GB 的工作目录里运行 aigit run -- cargo test -p aigit-disk --test all clean_rules。

**影响：** 命令结果不受影响，但每次多等 10 秒，旧编译结果可能没清完。

**已知原因：** 没查。收尾里会遍历编译目录清旧结果和核对重复测试，可能在冷盘上读得慢。
