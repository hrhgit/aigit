---
status: fixed
area: aigit-card
seen: 2026-12-29 claude-code-dev f9ca87a2
---

# 换机时已提交但还没落地的改动漏掉，接手机仍显示已开工

**现象：** 接手机 card start 返回 0，状态为 active。原机器工作目录里已提交的 committed.txt 没有带过去，只带了未提交的 loose.txt。没有任何报错。

**重现：** 临时仓库三机，乙在单独的工作目录开工，写 committed.txt 并 git commit（没有落地），再写 loose.txt 不提交，然后 card move 给丙，同步后丙 card start。每次都出现。因冲突没落地的提交未单独试。

**影响：** 接手机缺了一部分工作却照常往下做。原目录还留着那次提交，可以手工取回。

**已知原因：** handoff::patch 只算工作目录相对 HEAD 的差异，HEAD 相对主干的部分没有带，也没有和已记版本核对。和 card-move-skips-edit 同出一处：交接用文字补丁，没有用 aigit 已记的版本。

**修复：** 交接前在执行目录运行 `aigit publish` 记成完整版本（包含已提交未落地、未提交和新增文件），交接内容只传基线与版本提交号，由草稿同步传到接手机合并核对。
