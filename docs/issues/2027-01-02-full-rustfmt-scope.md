---
status: fixed
kind: need
area: aigit-setup
seen: 2027-01-02 ruihuas-MacBook-Air.local 8bc61b58
---

# 全仓格式检查会把无关插件问题混入当前改动，缺少分层检查说明

检查自动跟进优化（卡 `1378a497`）时，手动运行 `cargo fmt --all -- --check` 因其他插件已有的格式差异失败。本次修改的 Rust 文件单独检查通过，改动已落地。

## 怎样复现

在临时副本中让一个无关插件的 Rust 文件留有格式差异，保持 `aigit` 包格式正确。分别运行 `cargo fmt -p aigit -- --check` 和 `cargo fmt --all -- --check`，比较报告中的文件。后者还会检查那个插件，容易让人误以为当前改动有问题，继而修改无关文件。

仓库提供的 `.aigit/checks/rustfmt.sh` 只查候选改动新增、修改或改名的 Rust 文件。记录时 `.aigit/setup.json` 的 `pre_land` 为空，本机也没有登记 `aigit.preLand`。这次全仓检查由手动命令触发。

## 希望达到的效果

日常只查本次改动的文件，需要时扩大到相关包。汇合或发布时如需全仓检查，单独报告结果，标明出现差异的文件和所属包，区分本次引入的差异和已有差异。

**处理：** 清掉 3 个存量文件，主干设置重新登记落地前检查 rustfmt，只查这次落地改到的 Rust 文件。AGENTS.md 写明平时只查自己改的文件，全仓检查留给汇合和发布。
