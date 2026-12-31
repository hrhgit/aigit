# `aigit-agent` 插件包（Codex）

Codex 通过本地市场 `aigit` 安装 `aigit-agent@aigit`。插件把以下八个事件交给仓库登记的 `aigit-agent-codex hook <事件>`，由适配程序与 `aigit-agent` 通信。

- `SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`
- `SubagentStop`、`Stop`、`Interrupt`、`SessionEnd`

## 安装

安装 Codex CLI，把 `aigit`、`aigit-setup`、`aigit-agent` 和 `aigit-agent-codex` 放在同一个 `bin` 目录并加入 `PATH`。源码构建时可运行 `cargo build --locked -p aigit -p aigit-setup -p aigit-agent -p aigit-host-codex`，将构建目录的 `debug` 加入 `PATH`。

在目标仓库运行以下命令。安装默认使用当前用户的全局配置，`--dry-run` 列出影响范围。

```sh
aigit setup --only agent --dry-run
aigit setup --only agent
```

已有 `aigit-agent` 的仓库可用 `aigit setup --host codex` 单独安装这一家。Codex 只支持用户全局安装，也可显式加 `--global`。使用 `--project` 时，安装命令只核对已有全局插件并在已装好时补上仓库登记，卸载命令跳过全局插件。Codex 插件由同一 `$CODEX_HOME`（默认 `~/.codex`）下的仓库共用。

这里的 `hooks/hooks.json` 是打包模板。适配程序把 `program` 的绝对路径写入八条命令，在 `$CODEX_HOME/aigit-marketplace` 生成专用市场，再调用 `codex plugin marketplace add` 和 `codex plugin add`。直接把模板目录另装为市场会造成来源冲突。

## 审阅和检查

在 Codex TUI 运行 `/hooks`，或打开桌面端 Settings → Hooks，逐项审阅并信任八条命令。用稳定入口升级时，只切换链接指向的版本即可。入口路径或包内容变化后，需要本人重新审阅，再重开会话。

```sh
git config --local --get aigit-agent.host.codex.path
aigit setup --host codex --check --json
codex plugin marketplace list --json
codex plugin list --json
```

核对 `aigit` 的来源是上述本地市场，`aigit-agent@aigit` 已启用。市场和 `$CODEX_HOME/plugins/cache/aigit/aigit-agent/<版本>` 下的 `hooks/hooks.json` 应各有八个事件，每个事件的一条命令均指向登记的原路径。

检查会实际运行一次登记的 `SessionStart` 命令，在临时目录请 Codex 核对八条命令的信任状态。返回 `installed: true` 表示文件和登记齐全，确认 `ok: true` 才算通过。

- `untrusted` 表示还未信任，Codex 会跳过命令。`modified` 表示已信任的内容有变，Codex 会报失败。按上面的步骤核对路径并重新审阅。
- 如果试跑失败，核对登记的程序路径、执行权限和 Codex CLI 版本，再按检查提示修复。
- 若 `aigit status` 报 `missing_hooks`，请在该会话使用的 `CODEX_HOME` 下运行检查。修复后在新会话改一个文件，用 `aigit agent turns` 和 `aigit who <文件>` 核对新会话的回合和写入。历史漏收会话按会话号单独显示。

检查发现同名异源、用户停用、旧入口或已改动的文件时，先按报错路径核对配置和缓存。旧版直接从发行目录安装的市场须由原安装方撤除。若本次中断在市场登记完成后，重跑原命令可接着完成装卸。

### Windows 桌面端访问 WSL 仓库

Windows 原生 Codex 和 WSL 内的 Codex 使用各自的配置。Windows 桌面端使用 WSL 仓库时，可在 Windows 本地插件包的八个 hook 中用下面的命令模板调用随包的 `hooks/wsl_bridge.py`。发行包中它位于 `<prefix>/current/hosts/codex/hooks/`。

```text
wsl.exe --distribution Ubuntu-24.04 --cd / --exec /usr/bin/python3 /home/user/.local/aigit/current/hosts/codex/hooks/wsl_bridge.py Stop
```

按实际发行版和安装目录替换命令中的路径，每条命令最后传各自的事件名。保留包模板里的 matcher 和超时设置。在 WSL 仓库登记 Linux 的 `aigit-agent-codex`，并在 Windows 桌面端审阅和信任这些命令。脚本把当前发行版的 Windows 路径换成 WSL 路径，再用 Linux 适配器处理事件。

## 卸载

全局卸载会影响共用该插件的所有仓库。先预演，再移除插件、市场登记和专用市场目录。

```sh
aigit setup --remove --host codex --dry-run
aigit setup --remove --host codex
```

卸载会保留仓库登记。需要彻底撤销本仓库登记时，再运行 `git config --local --unset-all aigit-agent.host.codex.path`。

[Codex 适配记录](../../../../docs/plus/agent/hosts/codex.md)介绍空闲叫醒和事件语义。[前端支持](../../../../docs/plus/agent/hosts/README.md)列出各前端的接入条件。
