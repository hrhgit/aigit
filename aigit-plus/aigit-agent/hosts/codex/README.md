# `aigit-agent` 插件包（Codex）

Codex 通过本地市场 `aigit` 安装 `aigit-agent@aigit`。插件把以下八个事件交给仓库登记的 `aigit-agent-codex hook <事件>`，由适配程序与 `aigit-agent` 底座通信。

- `SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`
- `SubagentStop`、`Stop`、`Interrupt`、`SessionEnd`

## 安装

安装 Codex CLI，把 `aigit`、`aigit-setup`、`aigit-agent` 和 `aigit-agent-codex` 放在同一个 `bin` 目录并加入 `PATH`。源码构建时可运行 `cargo build --locked -p aigit -p aigit-setup -p aigit-agent -p aigit-host-codex`，将构建目录的 `debug` 加入 `PATH`。

在目标仓库运行以下命令。`--global` 允许修改当前用户的宿主配置，`--dry-run` 列出影响范围。

```sh
aigit setup --only agent --global --dry-run
aigit setup --only agent --global
```

已有底座的仓库可用 `aigit setup --host codex --global` 单独安装这一家。Codex 插件由同一 `$CODEX_HOME`（默认 `~/.codex`）下的仓库共用。在另一个仓库执行 `aigit setup --only agent` 时，安装程序可为已装好的全局插件补上仓库登记。

这里的 `hooks/hooks.json` 是打包模板。适配程序把 `program` 的绝对路径写入八条命令，在 `$CODEX_HOME/aigit-marketplace` 生成专用市场，再调用 `codex plugin marketplace add` 和 `codex plugin add`。直接把模板目录另装为市场会造成来源冲突。

## 审阅和检查

在 Codex TUI 运行 `/hooks`，或打开桌面端 Settings → Hooks，逐项审阅并信任八条命令。入口变更后请重新审阅并重开会话。`setup` 检查插件登记和缓存，信任由用户在 Codex 中确认。

```sh
git config --local --get aigit-agent.host.codex.path
aigit setup --host codex --global --check --json
codex plugin marketplace list --json
codex plugin list --json
```

核对 `aigit` 的来源是上述本地市场，`aigit-agent@aigit` 已启用。市场和 `$CODEX_HOME/plugins/cache/aigit/aigit-agent/<版本>` 下的 `hooks/hooks.json` 应各有八个事件，每个事件的一条命令均指向登记的原路径。

检查发现同名异源、用户停用、旧入口或已改动的文件时，先按报错路径核对配置和缓存。旧版直接从发行目录安装的市场须由原安装方撤除。若本次中断在市场登记完成后，重跑原命令可接着完成装卸。

## 卸载

全局卸载会影响共用该插件的所有仓库。先预演，再移除插件、市场登记和专用市场目录。

```sh
aigit setup --remove --host codex --global --dry-run
aigit setup --remove --host codex --global
```

卸载会保留仓库登记。需要彻底撤销本仓库登记时，再运行 `git config --local --unset-all aigit-agent.host.codex.path`。

[Codex 适配记录](../../../../docs/plus/agent/hosts/codex.md)介绍空闲叫醒和事件语义。[前端支持](../../../../docs/plus/agent/hosts/README.md)列出各前端的接入条件。
