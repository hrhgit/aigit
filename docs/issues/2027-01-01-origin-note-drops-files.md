---
status: open
area: aigit-agent
seen: 2027-01-01 claude-code-dev d3392e06
---

# 来源说明会漏掉同次提交第 13 个起的文件，以及开工后才出现的改动

**现象：** 三种情况没有来源说明。一，一次提交改 14 个文件，读第 1 个时列出前 12 个和“另外 2 个文件”，之后读第 14 个没有任何说明。二，同目录另一个会话在本会话开工后写了 peer.txt，git status 列出它，没有说明。三，合并冲突途中，git status 列出主干带来的 other.txt，说明里讲的却是无关的 api.txt。

**重现：** 已装的 0.4.0 (c44397d6)，用 Claude 的 hook 在临时仓库各跑一次，都出现。其他宿主没试。

**影响：** 会话可能把别人的改动当成自己弄错的。可用 aigit who 查来源。

**已知原因：** delivery/access.rs 按整个提交记录说过没有，而 texts::files 最多列 12 个。origin::handoff 只在会话开始时取同目录的来源，合并途中的主干改动还不算跟上，也没有来源。改法和证明见 docs/plan-local/notice-rules.md。

**进展：** 第一种已修，只有列出过名字的文件才算说过，当前碰到的排在前面。第二、三种还在。

**2027-01-01 负责人定：** 来源写任务卡和那次落地，不写会话，见 docs/plan-local/notice-rules.md 的“来源写什么”。
