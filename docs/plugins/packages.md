# 插件包管理（已并入内置底座 `aigit plugins`）

独立插件包与大发行包已统一为同一套插件管理底座（内置命令 `aigit plugins`），设计、布局、带版本约束的依赖图、全仓库对齐与常驻服务热切换详见 [插件管理底座](base.md)。

```sh
aigit plugins apply --from <大包|目录>      # 按清单一次性安装/升级核心与插件并同步全部仓库
aigit plugins install <插件…> --from <来源>  # 安装/升级指定插件及传递依赖
aigit plugins list                           # 列出已激活核心、插件与已记录仓库
aigit plugins check                          # 核对完整性、入口与依赖版本约束
aigit plugins rollback [<插件>]              # 整批（tx.json）或单插件回退并重启常驻服务
aigit plugins remove <插件…> [--cascade]     # 反向依赖检查后安全卸载
aigit plugins dev [<单元…> | --all]          # 源码仓自动递增开发号并热装到全部仓库
aigit plugins exec <插件> -- <参数…>         # 运行当前激活版本的指定入口
```

所有单元（`core` 与各插件）统一使用 `plugin.json`（`schema: 2`），大包顶层含 `release.json`（`schema: 1`），本机统一落盘在 `~/.local/aigit/{bin/, core/<ver>/, plugins/<id>/<ver>/, repos.json, tx.json}`。`aigit` 与 `aigit setup` 统一通过 `~/.local/aigit/bin/` 稳定入口发现和调用插件。
