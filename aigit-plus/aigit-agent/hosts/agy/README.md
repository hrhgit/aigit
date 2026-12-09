# `aigit-agent` 的 Antigravity（`agy`）插件包

本目录是原生 Antigravity 插件包（`plugin.json` + `hooks.json`，包名与 `displayName`
均为 `aigit-agent`），把 Antigravity 的会话生命周期事件（`SessionStart`、`PreInvocation`、
`PreToolUse`、`PostToolUse`、`Stop`）转发给 `PATH` 上的 `aigit-agent hook agy <hook 名>`。

## 前提

- 已安装稳定版（或自行编译），`aigit` 和 `aigit-agent` 在 `PATH` 上
  （从图形界面或 IDE 启动 `agy` 时，装完稳定版需重新登录或重启宿主才看得到新的 `PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，
  登记 `aigit.onEvent` 与 `aigit.status`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行一条命令，`aigit setup` 会自动找到安装包里的 `hosts/agy/` 并装好
（详情见 `docs/plus/setup.md`）：

```sh
# 装在本仓库（复制到 .agents/plugins/aigit-agent/，不碰用户全局配置）
aigit setup

# 或装到用户全局（运行 agy plugin install，写入 ~/.gemini/config/plugins/aigit-agent/）
aigit setup --global
```

## 手动校验、安装、确认与卸载

以下均使用 `agy` 自带的插件管理命令，默认路径指向稳定版安装包里的
`~/.local/aigit/current/hosts/agy`（全局插件会安装到 `~/.gemini/config/plugins/aigit-agent/`）：

### 1. 离线校验插件包

```sh
agy plugin validate --strict ~/.local/aigit/current/hosts/agy
```

### 2. 安装

```sh
agy plugin install ~/.local/aigit/current/hosts/agy
```

也可在交互式 TUI 会话里输入（若 TUI 不展开 `~`，请写完整绝对路径）：

```text
/plugin install ~/.local/aigit/current/hosts/agy
```

若只想在单个项目生效，可复制到项目根目录下的 `.agents/plugins/aigit-agent/`；
开发者直接从源码仓库安装时，把路径换成 `aigit-plus/aigit-agent/hosts/agy`。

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
