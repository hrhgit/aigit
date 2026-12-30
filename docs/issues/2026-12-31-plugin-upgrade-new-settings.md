---
status: open
area: aigit-setup
seen: 2026-12-31 ruihuas-MacBook-Air.local e33ed5ca
---

# 插件升级后新增的已配置项可能仍未生效

**现象：** 主干 e33ed5ca 已写 aigit-card.modelAlias，旧版 card 在落地时不认识该项。仅升级 card 后，aigit settings 能看到 repo 中的 sol，但 values 为空，aigit card aliases 返回空列表。用同值执行 settings set 仍为空。

**重现：** 旧版 card 在仓库设置中加入 modelAlias 并落地，再用 aigit plugins dev card --no-repos 升级，检查 git config --get-all aigit-card.modelAlias 和 aigit card aliases。

**影响：** 主干有约定但新插件读不到。现场临时加同名本机键后用 settings set 同值触发刷新，确认生成配置已包含该项后删除临时键，列表恢复。

**已知原因：** settings/adopt.rs 的 Seen::stamp 计算了 setup 版本、主干设置来源和本机键名，没有包含插件声明的变化。旧生成文件仍被 is_done 判为有效。
