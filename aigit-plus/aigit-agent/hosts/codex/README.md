# `aigit-agent` 插件包（Codex）

把 Codex 会话接到 `aigit-agent` 的插件包（包名与 `displayName` 均为 `aigit-agent`，
市场名 `aigit`）。包内 `hooks/hooks.json` 登记了 8 个 hook：`SessionStart`、
`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`SubagentStop`、`Stop`、`Interrupt`、
`SessionEnd`，触发时调用 `aigit-agent hook codex <HookName>`。

> 本包已按 `codex-cli 0.173.0` 的本地市场与插件格式离线验证。

## 前提

- `aigit` 和 `aigit-agent` 位于 `PATH` 上（从桌面端或 IDE 启动时，装完稳定版需重新登录
  或重启宿主才看得到新的 `PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，
  登记 `aigit.onEvent` 与 `aigit.status`）。
- Codex 的 `hooks` 和 `plugins` 特性已开启（`codex-cli 0.173.0` 默认均为 `true`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup --global` 会自动找到 `hosts/codex/` 并完成市场登记
与插件安装（Codex 插件只支持 `$CODEX_HOME` 全局作用域，详见 `docs/plus/setup.md`）：

```sh
aigit setup --global
```

## 手动安装

安装包里的 `~/.local/aigit/current/hosts/codex` 同时包含插件清单（`.codex-plugin/plugin.json`）
和本地市场索引（`.agents/plugins/marketplace.json`）：

```sh
# 1. 把安装包里的目录登记为本地插件市场
codex plugin marketplace add ~/.local/aigit/current/hosts/codex

# 2. 安装并启用插件
codex plugin add aigit-agent@aigit
```

开发者直接从源码仓库安装时，把路径换成 `./aigit-plus/aigit-agent/hosts/codex`
（本地相对路径须以 `./` 开头）。

### 审阅并信任插件 hook（必须步骤）

经 `codex-cli 0.173.0` 实测，本地插件 hook 安装后初始为 `untrusted`，未信任会被静默跳过。
安装完成后需要二选一：

1. **交互式使用（TUI / 桌面端）**：在 Codex TUI 运行 `/hooks`（或桌面端 Settings -> Hooks），
   逐项审阅并信任 `aigit-agent@aigit` 的 8 条 hook。升级改动 `hooks/hooks.json` 后需重新信任。
2. **非交互自动化（`codex exec`）**：启动时显式传 `--dangerously-bypass-hook-trust`。

## 确认已安装

```sh
codex plugin marketplace list
codex plugin list --json
```

在 Codex TUI 运行 `/hooks` 可确认 8 条 `aigit-agent@aigit` hook 均为 `trusted`。

## 卸载

```sh
codex plugin remove aigit-agent@aigit
codex plugin marketplace remove aigit
```

## 闲着时叫醒

Codex 支持闲着时从外面叫醒：照常启动 `codex` 即可，不用开 daemon、也不用传口令
（底层走实验性的 `codex queue`，详见 `docs/plus/agent/hosts/codex.md`）。

## 各前端是否生效

CLI（`codex exec`）、TUI、Codex Desktop 与 IDE 扩展的完整支持与前提统一见
`docs/plus/agent/hosts/README.md`。
