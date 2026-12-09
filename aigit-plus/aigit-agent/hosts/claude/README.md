# `aigit-agent` 插件包（Claude Code）

把 Claude Code 的生命周期 hook 接到 `aigit-agent`（包名 `aigit-agent`，市场名 `aigit`），
让多个工作目录里的 agent 共享版本、早发现冲突、按时机落地。

本插件登记 10 个 hook（`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、
`PostToolUseFailure`、`PostToolBatch`、`SubagentStop`、`Stop`、`StopFailure`、`SessionEnd`），
不附带 skill、agent 或 MCP server，对模型上下文零固定开销。

## 前提

- 已安装 Claude Code CLI（完整支持 hook 配置建议 v2.1.295+；`--marketplace` 一步安装需要 v2.1.292+）。
- `aigit` 和 `aigit-agent` 位于 `PATH` 上（从桌面端或 IDE 扩展启动时，装完稳定版需重新登录
  或重启宿主才看得到 `~/.profile` 里的 `PATH`，也可写入 `~/.claude/settings.json` 的 `env.PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，
  登记 `aigit.onEvent` 与 `aigit.status`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup` 会自动找到安装包里的 `hosts/claude/` 并装好
（旧版曾按 `aigit-local` 市场装过的机器，重跑 `aigit setup` 会自动卸载旧名并换到 `aigit`；
详情见 `docs/plus/setup.md`）：

```bash
# 默认装在本仓库（--scope project，写入 .claude/settings.json）
aigit setup

# 或装到用户全局（--scope user，写入 ~/.claude/settings.json）
aigit setup --global
```

## 手动安装

下面路径默认指向稳定版安装包里的 `~/.local/aigit/current/hosts/claude`。

### 方式一：通过本地市场安装（推荐，跨会话生效）

一步添加本地市场并安装（Claude Code v2.1.292+）：

```bash
claude plugin install aigit-agent --marketplace ~/.local/aigit/current/hosts/claude
```

或分两步（兼容更早版本）：

```bash
claude plugin marketplace add ~/.local/aigit/current/hosts/claude
claude plugin install aigit-agent@aigit
```

默认安装到 `user` 作用域（写入 `~/.claude/settings.json`）。可加 `--scope project`
（写入 `.claude/settings.json`）或 `--scope local`（写入 `.claude/settings.local.json`）。

在已有交互式会话里也可以用斜杠命令（若不展开 `~`，请写完整绝对路径）：

```text
/plugin marketplace add ~/.local/aigit/current/hosts/claude
/plugin install aigit-agent@aigit
```

装好后在已有会话中运行 `/reload-plugins`，或新开会话即可生效。

### 方式二：仅在单次会话试用（不写入配置）

```bash
claude --plugin-dir ~/.local/aigit/current/hosts/claude
```

开发者直接从源码仓库安装时，把路径换成 `./aigit-plus/aigit-agent/hosts/claude`
（相对路径须以 `./` 或 `../` 开头）。

## 确认已安装

```bash
claude plugin list
claude plugin details aigit-agent@aigit
claude plugin validate --strict ~/.local/aigit/current/hosts/claude
```

预期在 `claude plugin list` 中看到 `aigit-agent@aigit`（`enabled: true`），在
`claude plugin details` 中看到全部 10 个 hook。在交互式会话中也可运行 `/plugin` 或 `/hooks`。

## 卸载与禁用

```bash
claude plugin disable aigit-agent@aigit
claude plugin uninstall aigit-agent@aigit
claude plugin marketplace remove aigit
```

（若装在 `project` 或 `local` 作用域，卸载时对应加上 `--scope`；移除市场会自动卸载其下插件。）

## 闲着时叫醒

Claude Code 支持闲着时从外面叫醒（Unix 平台，通过默认开启的跨会话消息本机套接字）：
照常启动 `claude` 即可，不用改启动方式、也不用传口令；失败或未启用时自动退回下一轮送达。
详见 `docs/plus/agent/hosts/claude.md` 与 `docs/plus/agent/wake.md`。

## 各前端是否生效

CLI、TUI、Claude Desktop、VS Code、JetBrains 与 Web / Remote Control 的完整支持与例外
统一见 `docs/plus/agent/hosts/README.md`。
