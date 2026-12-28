# `aigit-agent` 插件包（Claude Code）

把 Claude Code 的生命周期 hook 接到 `aigit-agent`（包名 `aigit-agent`，市场名 `aigit`），
让多个工作目录里的 agent 共享版本、早发现冲突、按时机落地。

本插件登记 10 个 hook（`SessionStart`、`UserPromptSubmit`、`PreToolUse`、`PostToolUse`、
`PostToolUseFailure`、`PostToolBatch`、`SubagentStop`、`Stop`、`StopFailure`、`SessionEnd`），
不附带 skill、agent 或 MCP server，对模型上下文零固定开销。

## 前提

- 已安装 Claude Code CLI（完整支持 hook 配置建议 v2.1.295+；`--marketplace` 一步安装需要 v2.1.292+）。
- `aigit`、`aigit-agent`、`aigit-agent-claude` 和 `aigit-setup` 安装在同一个 `bin` 目录，目录在 `PATH` 上。从桌面端或 IDE 启动时，装好后重启宿主。
- 从源码运行时，在仓库根目录执行 `cargo build --locked -p aigit -p aigit-agent -p aigit-host-claude -p aigit-setup`，把构建目录下的 `debug` 加入 `PATH`。只构建了这些程序时，用 `aigit setup --only agent` 接入。

## 安装

在目标仓库根目录运行。`aigit setup` 发现 `claude` 后，会把随包适配程序的绝对路径登记到本仓库的 `aigit-agent.host.claude.path`。适配程序在 Claude 配置目录下生成 `aigit-marketplace`，十个事件都调用登记的程序。

```bash
aigit setup --dry-run
# 默认用户全局范围，写入 ~/.claude/settings.json
aigit setup

# 只装在本仓库（--scope project，写入 .claude/settings.json）
aigit setup --project
```

仓库已经装好 `aigit-agent` 时，可用 `aigit setup --host claude` 单独接入 Claude。全局范围的原生插件由各仓库共用，每个仓库仍需单独登记宿主。请勿再手工添加第二套 hook。

## 确认已安装

```bash
git config --local --get aigit-agent.host.claude.path
aigit setup --host claude --check --json
claude plugin details aigit-agent@aigit
```

默认就是用户全局范围，检查命令无需加 `--global`。只查本仓库时加 `--project`。在 Claude 的 `/hooks` 或插件详情中核对全部十个事件，每个事件应只有一条 aigit 命令，指向登记的 `aigit-agent-claude hook <事件>`。`aigit-agent hosts --json` 只列 `aigit-agent` 内置入口。

如果检查报告市场来源不符、缓存过期或重复入口，先核对本地市场和客户端缓存，更新插件并重开会话，再复查。`aigit-agent` 不转发已撤销的命令。

## Windows 版 Claude 打开 WSL 里的仓库

两边都装 aigit。WSL 里照常在仓库中运行 `aigit setup`。Windows 上在任意一个本地 git 仓库里运行一次 `aigit setup --host claude`，
然后重开会话。这一步需要 `PATH` 上有 `claude` 命令，桌面版自带的那份不在 `PATH` 上。
装好后用 Windows 版打开一次仓库，再在 WSL 的仓库里运行 `aigit setup --host claude --check`，它会说出有没有收到过 Windows 版转来的 hook。

## 卸载与禁用

```bash
aigit setup --remove --host claude --dry-run
aigit setup --remove --host claude
```

默认卸载用户全局接入。只卸载本仓库的项目接入时加 `--project`。卸载后会保留仓库登记。确认不再使用这个程序时，可运行 `git config --local --unset-all aigit-agent.host.claude.path`。

## 闲着时叫醒

Claude Code 支持闲着时从外面叫醒（Unix 平台，通过默认开启的跨会话消息本机套接字）：
照常启动 `claude` 即可，不用改启动方式、也不用传口令；失败或未启用时自动退回下一轮送达。
详见 `docs/plus/agent/hosts/claude.md` 与 `docs/plus/agent/wake.md`。

## 各前端是否生效

CLI、TUI、Claude Desktop、VS Code、JetBrains 与 Web / Remote Control 的完整支持与例外
统一见 `docs/plus/agent/hosts/README.md`。
