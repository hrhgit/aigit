# aigit-agent Codex 插件包

把 Codex 会话接到 `aigit-agent` 的插件包。包内通过 `hooks/hooks.json` 登记了 8 个 hook：`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`SubagentStop`、`Stop`、`Interrupt`、`SessionEnd`，触发时调用 `aigit-agent hook codex <HookName>`。`Interrupt` 和 `SessionEnd` 只记录结束事件，不尝试续行。

> 本包已按 `codex-cli 0.173.0` 的本地市场与插件格式离线验证。

## 前提

- `aigit` 和 `aigit-agent` 可执行文件在 `PATH` 上（从桌面端或 IDE 启动时，装完稳定版需重新登录或重启宿主才看得到新的 `PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，登记 `aigit.onEvent` 与 `aigit.status`）。
- Codex 的 `hooks` 和 `plugins` 特性已开启（`codex-cli 0.173.0` 默认均为 `stable` / `true`，不要在 `~/.codex/config.toml` 里设置 `[features] hooks = false`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup --global` 会自动找到安装包里的 `hosts/codex/` 并完成市场登记与插件安装（Codex 插件只支持 `$CODEX_HOME` 全局作用域，因此需要 `--global`，详情见 `docs/plus/setup.md`）：

```sh
aigit setup --global
```

## 手动安装

安装包里的 `~/.local/aigit/current/hosts/codex` 同时包含插件清单（`.codex-plugin/plugin.json`）和本地市场索引（`.agents/plugins/marketplace.json`），可直接作为本地市场添加后安装：

```sh
# 1. 把安装包里的目录登记为本地插件市场
codex plugin marketplace add ~/.local/aigit/current/hosts/codex

# 2. 安装并启用插件
codex plugin add aigit-agent@aigit
```

开发者直接从源码仓库安装时，把上述路径换成 `./aigit-plus/aigit-agent/hosts/codex`（本地相对路径须以 `./` 开头）。

### 审阅并信任插件 hook（必须步骤）

经 `codex-cli 0.173.0` 实测，通过本地插件安装的 hook 属于非托管 hook（`source: "plugin"`、`isManaged: false`），安装后的初始状态为 **`untrusted`**；未信任的 hook 会被 Codex 静默跳过，不会执行。

安装完成后需要二选一：

1. **交互式使用（TUI / 桌面端）**：打开 Codex TUI 运行 `/hooks`（或在桌面端 Settings -> Hooks），逐项审阅并信任 `aigit-agent@aigit` 的 8 条 hook。信任后 Codex 会把对应条目的哈希记入 `~/.codex/config.toml` 的 `[hooks.state."<key>"]`。如果之后升级插件改了 `hooks/hooks.json`，状态会变成 `modified`，需要重新信任。
2. **非交互自动化（`codex exec`）**：若未在 `config.toml` 中持久化信任，可在启动时显式传入 `--dangerously-bypass-hook-trust`（仅用于已审计的自动化环境）。

## 确认已安装

```sh
# 确认本地市场已登记
codex plugin marketplace list

# 确认插件已安装且 enabled: true
codex plugin list --json
```

此外，在 Codex TUI 中运行 `/hooks` 可确认 8 条 `aigit-agent@aigit` hook 均已加载且状态为 `trusted`（没有 load warnings / errors）。

## 卸载

```sh
# 卸载插件并清理本地缓存（~/.codex/plugins/cache/aigit/aigit-agent/）
codex plugin remove aigit-agent@aigit

# 如不再需要本地市场条目，一并移除
codex plugin marketplace remove aigit
```

## 闲着时叫醒

Codex 会话支持闲着时从外面叫醒：照常启动 `codex` 即可，不用开 daemon、也不用传口令（需 `codex` 在 `PATH` 上，底层走实验性的 `codex queue`；规则和局限见仓库文档 `docs/plus/agent/hosts/codex.md`）。

## 各前端生效情况

按 `codex-cli 0.173.0` 本地检查与公开文档整理（未在本机实测桌面端和 IDE GUI）：

| 前端 | 插件与 hook 是否生效 | 说明与前提 |
|---|---|---|
| 命令行非交互（`codex exec`） | 生效 | 读取 `$CODEX_HOME`（默认 `~/.codex`）下的已装插件和 hook；需要已信任 hook 或传入 `--dangerously-bypass-hook-trust`。 |
| 交互式 TUI（`codex`） | 生效 | 与 `codex-cli` 共用同一份 `$CODEX_HOME` 与底层 `app-server` 引擎；可通过 `/hooks` 直接审阅信任插件 hook。 |
| 桌面端（Codex Desktop App） | 生效（有前提） | 公开文档说明桌面端运行在同一 `codex app-server` 之上，支持安装本地插件并在 Settings -> Hooks 管理 hook 信任；但需确保桌面端自带的 `codex` 版本支持插件 hook、hook 已完成信任（曾有社区反馈桌面端启用后未写入 `trusted_hash`，必要时需在 TUI `/hooks` 确认），且 `aigit-agent` 在桌面端进程的 `PATH` 中可见。 |
| IDE 扩展（VS Code `openai.chatgpt` 等） | 视内嵌运行时与配置而定，未实测确认 | 公开文档与社区议题显示 VS Code 扩展通过 `codex app-server` 运行，支持读取 `~/.codex` 的插件与 `hooks.json`，但受限于：扩展内嵌 `codex` 二进制版本是否跟上插件 hook、hook 信任是否已在 `$CODEX_HOME/config.toml` 落盘，以及扩展子进程的 `PATH` 是否包含 `aigit-agent`。其他 IDE（如 JetBrains）插件/hook 生效情况：**没查到**。 |
