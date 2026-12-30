---
status: fixed
area: aigit-agent
seen: 2026-12-30 claude-code-dev 94bdbfac
---

# 后台命令先 cd 到别的工作目录再跑，占位却记在会话目录，测试中途代码被主干换掉

**现象：** Claude 会话在 /home/herh/aigit，用后台方式跑 cd /home/herh/aigit-disk-tight 再跑测试。运行期间占位只出现在主检出，aigit-disk-tight 一个也没有。12:38 到 12:57 的一次测试里，这个目录在 12:39、12:46、12:51 三次自动跟上主干。

**重现：** 在一个已接入目录里开 Claude 会话，后台运行 cd <另一个已接入目录> && sleep 300。用 aigit hold --list 看两个目录，再从别处落地一笔，看另一个目录会不会跟上。

**影响：** 测试编译到一半源码被换，报出不存在的编译错误，计时也会混进无关的重编。反过来，会话目录被白占，主检出一直跟不上主干。绕过：跑之前在目标目录手工运行 aigit hold <键> --for <秒>。

**已知原因：** 占位按会话的工作目录登记。命令里的 cd 没有算进去。没有查适配器能不能拿到命令实际运行的目录。

**处理：** aigit test exec 排到后按实际启动目录独立占位，运行中续期，结束释放。Codex 按 workdir 保护目标目录，Claude 只报告换过目录时放开原占位。脚本内部换目录的限制和用法见 docs/plus/agent/holds.md。
