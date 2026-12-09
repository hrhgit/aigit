# `aigit-agent` 的 Antigravity（`agy`）插件包

本目录是原生 Antigravity 插件包（`plugin.json` + `hooks.json`），把 Antigravity 的会话生命周期事件（`SessionStart`、`PreInvocation`、`PreToolUse`、`PostToolUse`、`Stop`）转发给 `PATH` 上的 `aigit-agent hook agy <hook 名>`。

## 前提

- 已安装稳定版（或自行编译），`aigit` 和 `aigit-agent` 在 `PATH` 上（从图形界面或 IDE 启动 `agy` 时，装完稳定版需重新登录或重启宿主才看得到新的 `PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，登记 `aigit.onEvent` 与 `aigit.status`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行一条命令，`aigit setup` 会自动找到安装包里的 `hosts/agy/` 并装好（详情见 `docs/plus/setup.md`）：

```sh
# 装在本仓库（复制到 .agents/plugins/aigit-agent/，不碰用户全局配置）
aigit setup

# 或装到用户全局（运行 agy plugin install，写入 ~/.gemini/config/plugins/aigit-agent/）
aigit setup --global
```

## 手动校验、安装、确认与卸载

以下均使用 `agy` 自带的插件管理命令，默认路径指向稳定版安装包里的 `~/.local/aigit/current/hosts/agy`（全局插件会安装到 `~/.gemini/config/plugins/aigit-agent/`）：

### 1. 离线校验插件包

```sh
agy plugin validate --strict ~/.local/aigit/current/hosts/agy
```

### 2. 安装

在 shell 里运行：

```sh
agy plugin install ~/.local/aigit/current/hosts/agy
```

也可以在交互式 TUI 会话里输入（若 TUI 不展开 `~`，请写完整绝对路径）：

```text
/plugin install ~/.local/aigit/current/hosts/agy
```

（如果只想在单个项目里生效、不装进全局配置，可以把 `~/.local/aigit/current/hosts/agy` 复制为该项目根目录下的 `.agents/plugins/aigit-agent/`。开发者从源码仓库直接安装时，把上述路径换成 `aigit-plus/aigit-agent/hosts/agy` 即可。）

### 3. 确认已装上并生效

在 shell 里查看已安装插件及组件清单：

```sh
agy plugin list
agy plugin list --json
```

看到 `aigit-agent` 的 `"enabled": true` 且 `"hooks"` 含 `"aigit"` 即表示插件已装好并处于启用状态。在交互式 TUI 会话里，也可以输入 `/plugin list` 查看插件状态，或输入 `/hooks` 查看当前已加载的生命周期 hook。

### 4. 临时停用与重新启用

```sh
agy plugin disable aigit-agent
agy plugin enable aigit-agent
```

### 5. 卸载

```sh
agy plugin uninstall aigit-agent
```

（在 TUI 内可运行 `/plugin uninstall aigit-agent`。）

## 让闲着的会话能被叫醒

希望 `agy` 一轮做完闲着以后，有新冲突、落地失败或别的插件转交的待办时能自动开一轮接住，在仓库目录里带口令启动 `agy`：

```sh
ANTIGRAVITY_SERVER_CSRF_TOKEN=$(aigit agent wake-token) agy
```

可以在 shell 配置里设一个函数或别名（不在用着 aigit 的目录里照常启动）：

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

直接运行 `agy` 仍正常触发所有 hook，只是闲着时收不到外部叫醒，话照旧留到下一轮。规则和局限见仓库文档 `docs/plus/agent/wake.md`。

## 各前端是否生效

按 Antigravity 官方文档（`docs/plugins.md`、`docs/hooks.md`、`docs/cli/acp.md`）核对结果如下：

| 前端 | 装上后是否生效 | 说明 |
|---|---|---|
| **命令行（非交互 `agy -p` / `--input-format stream-json`）** | **生效** | 与 TUI 同一个 `agy` 程序，自动加载 `~/.gemini/config/plugins/`（及工作区 `.agents/plugins/`）中已启用插件的 `hooks.json`。注意：若加 `--remote-agent` 把会话放到云端远端环境运行，本机插件和本机 `PATH` 上的 `aigit-agent` 不会自动带到远端（官方文档明确写明 local-only 插件不带入 remote sessions）。 |
| **TUI（终端交互 `agy`）** | **生效** | 读取同一套 `~/.gemini/config/plugins/`，在会话内可用 `/plugin` 和 `/hooks` 直接看到 `aigit-agent` 及其 `aigit` hook。 |
| **桌面端（Antigravity App / Antigravity 2.0）** | **生效** | 官方文档写明 Antigravity App 与 CLI 共用 `~/.gemini/config/plugins/` 并自动跨端同步（Cross-surface synchronization），插件启用时其中打包的 `hooks.json` 自动执行，也可在 **Customizations > Installed** 中管理。 |
| **独立 IDE（Antigravity IDE）** | **生效** | 官方文档写明 Antigravity IDE 支持 Plugins 与 Hooks，全局插件目录同样为 `~/.gemini/config/plugins/`（工作区级为 `.agents/plugins/`），可在侧栏 **Customizations** 菜单查看。 |
| **编辑器扩展（VS Code / Visual Studio / Eclipse）** | **生效** | 官方 `Plugins` 与 `Hooks` 文档顶部的支持列表均明确包含 VS Code、Visual Studio、Eclipse 扩展，并与本机共用 `~/.gemini/` 配置体系。 |
| **其他 ACP 编辑器扩展（JetBrains / Android Studio / Zed / Xcode 等）** | **hook 生效；IDE 内独立插件管理界面没查到** | 官方 `Hooks` 文档支持列表包含 JetBrains、Android Studio、Zed、Xcode；`ACP` 文档说明这些编辑器通过启动本机 `agy acp` 子进程运行 agent，复用 `agy` 的配置与自定义项，因此经 `agy plugin install` 装到 `~/.gemini/config/plugins/` 的插件 hook 会随 `agy acp` 生效。这些 ACP 编辑器里是否有单独的图形化插件管理面板，公开文档里**没查到**。 |
