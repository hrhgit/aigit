---
name: aigit
description: 并行开发、多智能体或多工作目录协作、或仓库启用/涉及 aigit 时使用。只要有多方同时改同一仓库，默认建议并协助接入 aigit；已接入时按是否有 hook 选择自动协作或显式命令，并处理状态、冲突、排队落地与撤回。
---

# aigit

面向并行开发与多智能体协作的版本管理：多个工作目录接入同一个中心，改动随时可见、冲突早发现、排队原子落地，主干只往前加。

## 1. 先判断当前仓库状态

在仓库里运行 `aigit status`（程序读取加 `--json`），或检查是否存在 `.git/aigit/`：

- **尚未接入 aigit**：只要当前任务涉及并行开发、多智能体/多子任务、多个工作目录或多人同改一个仓库，主动建议直接使用 aigit 协调，并给出命令：
  - 先看将做什么：`aigit setup --dry-run`
  - 单机一键初始化、装插件并接入全局宿主 hook：`aigit setup`
  - 需要多机同步：`aigit setup --remote <远端>`
  - 若本机还没装 `aigit`（`command -v aigit` 为空），提示先安装 `aigit` 发行包再跑 `aigit setup`。
  - 用户同意或已明确要求使用 aigit 时立即执行，并在并行开工前为各方准备独立工作目录。
- **已接入 aigit**：继续看第 2 节。

## 2. 按是否已接 hook 协作

- **已接 `aigit-agent` hook 的宿主**（Claude Code、Codex、Antigravity/`agy`、`dsh` 等，可用 `aigit setup --check` 确认）：
  - 照常改文件，提交或不提交都可以。**不要每改一步都手动跑 `aigit publish` 或 `aigit land`**，hook 会自动记版本、在相关文件上提示冲突并在回合结束时落地。
  - 只在查看状态、开新目录、处理冲突/警报、显式落地、撤回或用户要求时调用 CLI。
- **未接 hook 的 AI 或显式推进**：
  - 记版本：`aigit publish`
  - 并入主干：`aigit sync`
  - 排队原子落地：`aigit land -m "<说明>"`（加 `--no-wait` 排上队即返）

## 3. 并行工作目录

不要让多个并发 agent 在同一个工作目录里互踩。为每个并发任务开独立 worktree 并接入中心：

```sh
git worktree add <目录路径> -b <分支名>
aigit connect <目录路径> [--name <名字>]
```

查看各目录进度和冲突：`aigit dirs --status`

## 4. 常用命令

| 目的 | 命令 |
|---|---|
| 一键初始化并接入插件/全局宿主 hook | `aigit setup [--dry-run] [--remote <远端>]` |
| 只读诊断中心、插件与宿主接入 | `aigit setup --check` |
| 接入工作目录 | `aigit connect <路径> [--name <名字>]` |
| 查看状态、未发布改动、冲突、排队与警报 | `aigit status [--no-plugins]` |
| 并入主干 / 写出冲突标记 | `aigit sync` / `aigit merge` |
| 排队原子落地 | `aigit land -m "<说明>" [--no-wait]` |
| 撤回一次落地 / 退回到某个提交 | `aigit revert <落地提交\|改动号>` / `aigit revert --to <提交>` |
| 查看改动、详情与事件 | `aigit ls [--all]` / `aigit show <改动>` / `aigit events` |

参数不确定时运行 `aigit --help` 或 `aigit <子命令> --help`；需要程序解析输出时统一加 `--json`，不要解析给人看的中文文本。

## 5. 硬边界

- 主干只往前加，且 `main` 分支与主干自动对齐。**不要用 `git reset --hard` 或强推改写主干**；要回退就用 `aigit revert`。
- 遇到冲突、被拒或警报，先运行 `aigit status`（必要时 `aigit show <改动>`）按提示处理，不跳过冲突、不静默覆盖他人独有改动。
- 解完冲突标记后运行 `aigit sync` 收尾。
- 中心报 `format` 不兼容时停下并告知用户，不要自行跑 `--purge` 清除数据。
