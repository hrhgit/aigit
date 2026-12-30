---
status: fixed
area: aigit
seen: 2026-12-30 claude-code-dev ac64cbe7
---

# 落地途中被杀，文件和暂存区都已是新版本，仍要手工 sync --recover

**现象：** aigit sync 报“引用在原处，可这一步可能已经动过它，文件或暂存区也没回到写之前，判断不了”，涉及的文件一栏是空的。这时工作目录和暂存区的内容都等于目标提交，只差目录的分支没挪。aigit status 同时提示“HEAD 还没跟上，运行 aigit sync 把它做完”，和 sync 的说法矛盾。

**重现：** python3 docs/plan-native/trials/crash.py aigit 80 4。2026-12-30 杀 163 次出现 7 次。

**影响：** 干活的目录停在那里，不能继续落地，直到有人按确认码恢复。7 次里有 2 次恢复一次后仍不一致，原因没查。

**已知原因：** crates/aigit/src/workdir/write/step_verdict.rs 判成 Unknown。文件和暂存区都已等于目标时，也许可以直接补挪分支，没有验证。

**处理：** 分支变动记录、实际文件和暂存区共同证明这一回只差挪分支时，普通 sync 续完。重置或记录缺失时保留现场。手工恢复也会列出只改过暂存区的路径。原试验的两次额外复跑没有保留现场，不能逐次确认未对齐的位置。
