# aigit-agent 插件（Claude Code）

把 Claude Code 的生命周期 hook 接到 `aigit-agent`，让多个工作目录里的 agent 共享版本、早发现冲突、按时机落地。

本插件登记 10 个 hook（`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`PostToolBatch`、`SubagentStop`、`Stop`、`StopFailure`、`SessionEnd`），不附带 skill、agent 或 MCP server，对模型上下文零固定开销。`PostToolBatch` 用于分隔并行工具批次，`StopFailure` 和 `SessionEnd` 只用于记录结束事件，不向模型回话。

## 前提

- 已安装 Claude Code CLI（完整支持 hook 配置建议 v2.1.295+；`--marketplace` 一步安装需要 v2.1.292+）。
- `aigit` 和 `aigit-agent` 可执行文件位于 `PATH` 上（从桌面端或 IDE 扩展启动时，装完稳定版需重新登录或重启宿主才看得到 `~/.profile` 里的 `PATH`，也可写入 `~/.claude/settings.json` 的 `env.PATH`）。
- 仓库侧按需完成 `aigit setup`（或手动运行 `aigit init` 与 `aigit agent install`，登记 `aigit.onEvent` 与 `aigit.status`）。

## 推荐：用 `aigit setup` 自动安装

在目标仓库根目录运行，`aigit setup` 会自动找到安装包里的 `hosts/claude/` 并装好（详情见 `docs/plus/setup.md`）：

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
claude plugin install aigit-agent@aigit-local
```

默认安装到 `user` 作用域（写入 `~/.claude/settings.json` 的 `enabledPlugins`，本机所有仓库生效）。可加 `--scope project`（写入 `.claude/settings.json`）或 `--scope local`（写入 `.claude/settings.local.json`）。

在已经打开的交互式会话里，也可以用斜杠命令（若会话内不展开 `~`，请写成完整绝对路径）：

```text
/plugin marketplace add ~/.local/aigit/current/hosts/claude
/plugin install aigit-agent@aigit-local
```

装好后在已有会话中运行 `/reload-plugins`，或新开会话即可生效。

### 方式二：仅在单次会话试用（不写入配置）

```bash
claude --plugin-dir ~/.local/aigit/current/hosts/claude
```

开发者直接从源码仓库安装时，把上述路径换成 `./aigit-plus/aigit-agent/hosts/claude`（相对路径须以 `./` 或 `../` 开头，否则 Claude Code 会当成 GitHub `owner/repo`）。

## 确认已安装

在终端检查：

```bash
claude plugin list
claude plugin details aigit-agent@aigit-local
```

预期在 `claude plugin list` 中看到 `aigit-agent@aigit-local`（`enabled: true`），在 `claude plugin details` 中看到 10 个 hook：`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、`PostToolUseFailure`、`PostToolBatch`、`SubagentStop`、`Stop`、`StopFailure`、`SessionEnd`。

在交互式会话里也可以检查：

- 运行 `/plugin` 打开 **Installed** 标签页查看 `aigit-agent` 是否已启用，以及 **Errors** 标签页确认无加载错误；
- 运行 `/hooks` 查看已注册的 10 个 hook 事件。

离线校验插件包本身（不需要登录或调用模型）：

```bash
claude plugin validate --strict ~/.local/aigit/current/hosts/claude
```

## 卸载与禁用

只暂时关掉（保留安装记录）：

```bash
claude plugin disable aigit-agent@aigit-local
```

彻底卸载插件（如果装在 `project` 或 `local` 作用域，对应加上 `--scope`）：

```bash
claude plugin uninstall aigit-agent@aigit-local
```

如果不再需要本地市场登记，可一并移除（注意：移除市场会自动卸载该市场下所有插件）：

```bash
claude plugin marketplace remove aigit-local
```

## 闲着时叫醒

Claude Code 支持闲着时从外面叫醒（Unix 平台，通过默认开启的跨会话消息本机套接字）：照常启动 `claude` 即可，不用改启动方式、也不用传口令；核对会话处于 `idle` 后发送消息，失败或未启用时自动退回下一轮送达。规则和局限见仓库文档 `docs/plus/agent/hosts/claude.md` 与 `docs/plus/agent/wake.md`。

## 各前端是否生效

根据 Claude Code 官方文档（`hooks`、`plugins/install`、`plugins/loading`、`desktop`、`desktop-wsl`、`vs-code`、`jetbrains`），本机终端、桌面端本地会话与 VS Code 扩展共用 `~/.claude/settings.json`、`.claude/settings.json` 与 `.claude/settings.local.json`，同一套引擎触发相同的 hook 事件：

| 前端 | 装上后是否生效 | 说明与例外 |
|---|---|---|
| 命令行 / TUI（交互式 `claude`） | 生效 | 完整支持插件加载与全部 hook。 |
| 命令行非交互（`claude -p`） | 生效（常规模式） | 已安装的插件和 hook 正常加载；但 `--bare` 模式下会跳过用户/项目/插件 hook。 |
| 桌面端（Claude Desktop · Code 标签页） | 本地与 SSH 会话生效；WSL 与云会话不生效 | **本地会话**共用本机配置与插件，可直接在 `+` → **Plugins** 管理；**SSH 会话**需在远端主机安装。**WSL 会话**官方明确不支持插件；**云会话（Cloud）**与 **Cowork** 不读取本机 `user`/`local` 作用域插件。另注意桌面应用拉起子进程时的 `PATH` 需包含 `aigit-agent`。 |
| VS Code 扩展 | 生效 | 共用本机 `~/.claude/settings.json` 与仓库配置，也可用面板内 `/plugins` 管理；hook 正常触发。需注意 VS Code 启动环境下的 `PATH` 包含 `aigit-agent`。 |
| JetBrains IDE 插件（IntelliJ、PyCharm 等） | 生效 | 插件本身在 IDE 内置终端里直接运行 `claude` CLI，行为与终端 CLI 完全一致。 |
| Web（`claude.ai/code`）与移动端 | 不生效（云会话） / 远程控制随宿主机 | 纯云端会话不加载本机用户作用域插件且无本机 `aigit-agent`；通过 Remote Control 连接本机会话时，hook 仍在本机宿主机上执行。 |
