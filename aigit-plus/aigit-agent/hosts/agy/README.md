# `aigit-agent` 的 Antigravity（`agy`）插件包

本目录是原生 Antigravity 插件包模板（`plugin.json` + `hooks.json`，包名与 `displayName`
均为 `aigit-agent`），把 Antigravity 的会话生命周期事件（`SessionStart`、`PreInvocation`、
`PreToolUse`、`PostToolUse`、`Stop`）交由独立宿主适配程序 `aigit-agent-agy` 处理，
再按 `host-wire` v1 协议与 `aigit-agent` 底座通信。

同一事件只能保留一个生效入口，不要同时保留旧版 `aigit-agent hook agy ...` 配置。

## 前提

- 已安装稳定版（或自行编译），`aigit`、`aigit-agent` 与 `aigit-agent-agy` 在同一安装目录或 `PATH` 上
  （从图形界面或 IDE 启动 `agy` 时，装完稳定版需重新登录或重启宿主才看得到新的 `PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init`、`aigit agent install`，并登记
  `git config --local aigit-agent.host.agy.path <aigit-agent-agy 的绝对路径>`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行一条命令，`aigit setup` 会登记随包的 `aigit-agent-agy`，
并将渲染好绝对入口路径的插件包安装到项目目录或用户全局（详情见 `docs/plus/setup.md`）：

```sh
# 默认装到用户全局（运行 agy plugin install，写入 ~/.gemini/config/plugins/aigit-agent/）
aigit setup

# 只装在本仓库（写入 .agents/plugins/aigit-agent/）
aigit setup --project

# 只处理 agy（支持 --dry-run、--check、--remove、--project、--global）
aigit setup --host agy
```

如果仓库已有旧版或手工安装的 `.agents/plugins/aigit-agent/hooks.json`（没有生成物清单），
或存在额外的独立 `hooks.json` 重复引用 `aigit-agent`，`aigit setup` 会拒绝静默接管并保留原文件，
请核对并清理旧入口后重跑。

## 手动校验、安装、确认与卸载

以下均使用 `agy` 自带的插件管理命令。手动安装模板包时，确保 `aigit-agent-agy` 在 `PATH` 上，
且本机没有另一份重复的 `aigit-agent` hook；默认模板路径指向稳定版安装包里的
`~/.local/aigit/current/hosts/agy`（全局插件会安装到 `~/.gemini/config/plugins/aigit-agent/`）：

### 1. 离线校验插件包

```sh
agy plugin validate --strict ~/.local/aigit/current/hosts/agy
```

### 2. 安装与仓库登记

```sh
git config --local aigit-agent.host.agy.path ~/.local/aigit/current/bin/aigit-agent-agy
agy plugin install ~/.local/aigit/current/hosts/agy
```

也可在交互式 TUI 会话里输入（若 TUI 不展开 `~`，请写完整绝对路径）：

```text
/plugin install ~/.local/aigit/current/hosts/agy
```

若只想在单个项目生效，推荐使用 `aigit setup --host agy` 生成带绝对路径的 `.agents/plugins/aigit-agent/`；
开发者直接从源码仓库安装模板时，把路径换成 `aigit-plus/aigit-agent/hosts/agy`。

### 3. 确认已装上并生效

```sh
agy plugin list
agy plugin list --json
```

看到 `aigit-agent` 的 `"enabled": true` 且 `"hooks"` 含 `"aigit"` 即表示已启用。
在交互式 TUI 里也可输入 `/plugin list` 或 `/hooks` 查看。

### 4. 临时停用、重新启用与卸载

```sh
agy plugin disable aigit-agent
agy plugin enable aigit-agent
agy plugin uninstall aigit-agent
```

（在 TUI 内可运行 `/plugin uninstall aigit-agent`。）

## 让闲着的会话能被叫醒

希望 `agy` 一轮做完闲着以后，有新冲突、落地失败或别的插件转交的待办时能自动开一轮接住，
在仓库目录里带口令启动 `agy`：

```sh
ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token) agy
```

可以在 shell 配置里设一个函数（不在用着 aigit 的目录里照常启动）：

```sh
agyw() {
  local tok
  if tok=$(aigit agent wake-token 2>/dev/null); then
    ANTIGRAVITY_SERVER_CSRF_TOKEN="$tok" agy "$@"
  else
    agy "$@"
  fi
}
```

直接运行 `agy` 仍正常触发所有 hook，只是闲着时收不到外部叫醒，话留到下一轮。
规则和局限见 `docs/plus/agent/wake.md`。

## 各前端是否生效

CLI、TUI、Antigravity App、Antigravity IDE 及编辑器扩展的完整支持与例外（含
`--remote-agent` 限制）统一见 `docs/plus/agent/hosts/README.md`。
