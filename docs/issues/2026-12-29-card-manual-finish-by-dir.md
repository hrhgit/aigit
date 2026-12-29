---
status: open
area: aigit-card
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# 自己做的卡写完结果后，会因目录被删或同目录别人的改动一直不结束

**现象：** 一、改动已落地，工作目录随后删掉，卡一直是 active，每次查询都报“无法启动 git”。二、本会话的改动已落地并写了结果，同目录另一会话有未落地的改动，本会话的卡仍是 active。

**重现：** 一、写结果后落地，再 git worktree remove，查两次。二、同一目录两个 AIGIT_AGENT，后一个只 publish。每次都出现。

**影响：** 等它的卡不会开工。第一种不会自己恢复，可用 card drop 结束，但那样记成放弃。

**已知原因：** Cards::finish_manual 按整个目录核对有没有未落地的改动和未提交的文件，没有按这张卡名下的版本核对。
