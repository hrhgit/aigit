---
status: open
area: aigit-setup
seen: 2026-12-29 ruihuas-MacBook-Air.local 1e7e6abe
---

# 主干删掉检查脚本却保留检查名时，旧脚本让新设置通过校验

**现象：** 隔离仓库采用了新设置，原来的 aigit.reviewgate.program 消失，切换时没有 settings_refused。下一次落地返回 landed，检查结果带 decision=pass 和 infra=not_found。

**重现：** 仿照 aigit-setup/tests/settings.rs 的 arrives。主干配置 preLand=reviewgate，.aigit/checks/reviewgate.sh 以 1 退出，本机没有同名插件。setup 后模拟外机主干只删脚本，保留配置。等待设置事件处理完，查看程序路径、警报和下一次 land 的检查结果。

**影响：** 同一份错误配置在已装旧脚本的机器上可能被采纳。原先会被检查拒绝的改动进入主干。

**已知原因：** manifest::plan 查找缺失脚本的替代程序时调用 program::resolve_at，读到了上一份生成设置里的程序路径。adopt 换掉旧设置后路径随之失效。应按切换后的配置核对能否找到程序。
