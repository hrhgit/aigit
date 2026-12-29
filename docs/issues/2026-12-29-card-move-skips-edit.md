---
status: fixed
area: aigit-card
seen: 2026-12-29 ruihuas-MacBook-Air.local 1e7e6abe
---

# 换机接手时相似段落会让修改漏掉，仍显示已开工

**现象：** 用三个临时仓库复现。接手机运行 card start 返回 ok=true、state=active。重新读取 repeat.txt，第一段仍是 old，原机器工作目录的第一段已经是 new。

**重现：** 沿用 aigit-card/tests/facts.rs 的三机交接用例。起始文件逐行写 one、a、b、c、old、d、e、f、two、a、b、c、new、d、e、f、end。甲派给乙，乙开工后只把第一处 old 改成 new。丙请求换到自己，正常同步并认领。核对丙目录的第一段。

**影响：** 接手机依据旧文件继续工作，派工提示却声称改动已经接入。原机器保留了修改。

**已知原因：** handoff::restore 用 git apply --reverse --check 成功来判断已经接入。Git 在第二段也能匹配反向补丁，第一段因此没有修改。assign::start 随后清空接手卡的补丁。

**修复：** 删掉文字补丁与 `git apply --reverse --check` 路径，改为同步已记版本后按内核 `merge` 合并并经 `git read-tree -m -u` 写入，再核对真实磁盘文件与 git 对象树哈希。
