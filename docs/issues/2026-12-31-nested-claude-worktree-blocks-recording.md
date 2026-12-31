---
status: open
area: aigit
seen: 2026-12-31 claude-code-dev 6fc91d6a
---

# Claude Code 在仓库里开的工作目录会让外层目录记不下改动

**现象：** 2026-12-31 另一个会话在 .claude/worktrees/followup 开了 git worktree。外层目录 /home/herh/aigit 随后报“子模块或内嵌仓库的指向有变化（.claude/worktrees/followup）”，结束回合时没能记下改动。仓库没有子模块，这个目录是同一仓库登记过的另一棵工作树，git status 里只是未跟踪的 .claude/。

**重现：** 在已接入的仓库里运行 git worktree add .claude/worktrees/x，不忽略这个位置，再在外层运行 aigit status 或结束一轮。

**影响：** 外层目录的改动停止自动记录和落地。提示只说子模块，让人运行 git submodule update 或移动主干，两条都不对症。绕过：把 /.claude/worktrees/ 写进 .git/info/exclude，已在 claude-code-dev 上这样做，外层随即恢复。

**已知原因：** 没查代码。git worktree list 能认出同一仓库登记过的工作树，可以考虑跳过它们，或由 aigit setup 写好忽略项。
