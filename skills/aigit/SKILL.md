---
name: aigit
description: 并行开发、多智能体或多工作目录协作、或仓库启用/涉及 aigit（如共用 Git 目录下存在 `aigit/` 或收到 `aigit 提示`）时使用。指导多会话并行协作、统一安排编译和定向测试、仓库接入、宿主 hook 与常用协作命令。
---

# aigit

面向并行开发与多智能体协作的版本管理：多个工作目录接入同一个中心，改动随时可见、冲突早发现、排队原子落地，主干只往前加。

## 1. 并行协作原则

在启用了 aigit 的仓库里工作，遵守四条基本约定：

- **改代码前先开任务卡（装了 `aigit-card` 时）**：只要会修改代码或任何文件——**无论改动多小，哪怕是在对话中顺手改几行**——动手改文件前都必须先用 `aigit card new --title … --goal …` 开一张任务卡，标题 15 个字以内，目标只写一行，另写预计改动的文件或目录（`--file`）。会让别人照旧写就出错的接口、格式变化才写 `--alters`，没有就不填。做完后用 `aigit card done --result …` 记一句结果，没做完或没验证的（没编译、没跑测试）逐条写 `--left`；中途不用再管任务卡。纯问答、只读调研不改文件时不用开卡。
- **照平时那样干活**：已接 `aigit-agent` hook（Claude Code、Codex、Antigravity/`agy`、`dsh` 等，可用 `aigit setup --check` 确认）时，正常改文件、提交或不提交都可以。**不要每改一步都手动跑 `aigit publish` 或 `aigit land`**，hook 会自动记版本、提示冲突并落地。准备提交时发现工作区已干净，可能是改动已经自动落地；需要确认时运行 `aigit status` 或 `git log` 查看落地记录，避免重复应用改动。
- **其他会话同时改项目是正常的**：同仓可能有其他工作目录或会话并行修改，主干和当前目录都可能随时出现不属于当前任务的改动。**不要因此惊慌、回退或覆盖他人的修改**，只专注并改动自己任务的范围；想确认陌生改动的来源时，用 `aigit who <文件>` 或 `aigit dirs --status` 查看。
- **只做定向验证，不跑全仓测试和全仓检查**：只运行与自己改动相关的构建、单测和定向检查（格式化也只针对自己改过的文件），**默认不要跑全仓测试、全仓格式化或无关模块检查**（除非用户明确要求，或当前任务本身就是汇合验收）。看到主干或其他目录的测试失败、警报时，先确认是否与自己的改动有关（主干状态、其他目录警报与本目录待办可能同时出现）；确属其他并行任务或未就绪依赖的，保留现状并如实说明即可，不要顺手改无关模块或跳过断言。

## 2. 仓库接入与显式推进

运行 `aigit status`（程序读取加 `--json`）确认是否已接入；若是严格只读检查（`aigit status` 可能顺带触发主干对齐与工作目录更新），改为检查共用 Git 目录下是否存在 `aigit/`（worktree 下 `.git` 通常是文件，可用 `git rev-parse --git-common-dir` 定位）：

- **尚未接入 aigit**：只要当前任务涉及并行开发、多智能体/多子任务、多个工作目录或多人同改一个仓库，主动建议接入 aigit 并给出命令：
  - 预览将做什么：`aigit setup --dry-run`
  - 单机一键初始化、装插件并接入全局宿主 hook：`aigit setup`
  - 需要多机同步：`aigit setup --remote <远端>`
  - 若本机还没装 `aigit`（`command -v aigit` 为空），提示先安装 `aigit` 发行包再跑 `aigit setup`。
  - 用户同意或已明确要求使用 aigit 时立即执行，并在并行开工前为各方准备独立工作目录。
- **已接入但未接 hook（或需显式推进）**：
  - 记版本：`aigit publish`
  - 并入主干：`aigit sync`
  - 排队原子落地：`aigit land -m "<说明>"`（加 `--no-wait` 排上队即返）

## 3. 并行工作目录

不要让多个并发 agent 在同一个工作目录里互踩。为每个并发任务准备独立工作目录并接入中心：

```sh
# 路径不存在时自动新建 worktree 与分支并接入；已有 worktree 同样直接接入
aigit connect <目录路径> [--name <名字>]
```

查看各目录进度与冲突：`aigit dirs --status`

## 4. 统一安排编译和测试

装有 `aigit-run` 时，把每条耗资源的编译或定向测试单独交给 `aigit run --`。它在当前工作目录执行，沿用命令输出和退出码，结束后收回该次进程组和临时目录。主干整套验证由汇合方统一安排。

```sh
aigit run -- cargo check -p api
aigit run -- cargo test -p api --test orders create -- --exact
RUST_BACKTRACE=1 aigit run -- cargo test -p api --lib
aigit -C backend run -- pytest -k 'create or update'
```

- 第一个 `--` 后写原程序和参数。环境变量放在 `aigit` 前，保留引号、原命令自己的 `--` 和外层输出重定向。`cargo build`、`cargo clippy`、`go test`、`npm test`、`lake build` 等也用同一写法。一次只提交一条，避免在同一个脚本里并发启动多条重任务。
- 已接入且启用测试插件的仓库默认拦截常见前台命令，包括 `cargo test`、`cargo nextest run`、`cargo-nextest nextest run` 和 `pytest`。Claude Code 的 Bash 自动改写，等这次结果即可。Codex、agy 和 dsh 提示重试时，在原目录运行提示给出的完整命令。普通终端、管道、重定向和多条命令需主动使用 `aigit run`。仓库可用 `git config aigit-agent.testQueue false` 关闭拦截，设回 `true` 恢复。
- 先用 `aigit test local --plan` 看该测什么，再用 `aigit test local` 执行。Cargo 工作区默认只测改到的包，其余受影响的包由主干测试，需要时加 `--affected`。只想跑更少时用 `aigit run` 指定用例，不要自己放大到全仓。写大的范围会自动缩小，以最后一行说的实际范围为准，不要当成全仓通过。负责人要求整套验收或要复现失败时给 `aigit run` 加 `--full "<理由>"`。`local` 和后台快检会自行排队。
- 调度器自动记录提交时间和实际执行用时。不限制同时跑几个，跑得越久的命令分到的 CPU 越少，所以短测试不会被长测试挡住。只有要用同一个编译目录时才排队。把互相独立的测试分别提交。有先后依赖的步骤要等前一步结束再交下一步。
- 用 `aigit run jobs` 查看本账号跨仓库的队列、提交人和预计执行用时。用 `aigit run jobs --recent 10` 对照最近 10 次请求的排队、执行和总耗时，程序读取加 `--json`。首次执行后才有该测试的估计。已有相同版本、相同环境的检查能覆盖需求时，等它完成。
- 调度器自动识别当前 Agent。脚本已知发起会话时可在 `aigit` 前传 `AIGIT_AGENT=<宿主>/<会话号>`。

## 5. 常用命令

| 目的 | 命令 |
|---|---|
| 一键初始化并接入插件/全局宿主 hook | `aigit setup [--dry-run] [--remote <远端>]` |
| 只读诊断中心、插件与宿主接入 | `aigit setup --check` |
| 模型快捷词 | 用户说“用 sol”这类短语时，先用 `aigit card aliases --json` 查本仓库约定。匹配 `aliases[].name` 后，派卡或新建自动派工规则时只写 `--model sol`，用户指定强度时另加 `--effort <强度>`。查不到时按完整配置派卡，缺信息就询问用户 |
| 派给别的 agent 做（`aigit setup` 默认已启用派工） | `aigit card new --title <短标题> --goal <一行目标> --plan <步骤和背景> --done-when <怎样算做完> --to <宿主> --model <模型> --effort <强度> [--bound <这件事特有的边界>]… [--on <机器或 auto>] [--paused]`。派卡或追加时加 `--paused`，等 `aigit card continue <卡号>` 才排队。接替还没结束的旧卡加 `--replaces <旧卡号>`。用 `aigit agent models <宿主> [--on <机器>]` 查目标机器的模型和强度，`--all-machines` 查看全部机器 |
| 自动派工 | `aigit card watch new --every 30m --goal <目标> --plan <提示词> --to <宿主> --model <模型> --effort <强度>`。条件也可用 `--at <带时区的时间>`、`--test-failed <测试块或用例>`、`--completed <卡号>`、`--overdue <卡号> --estimate 45m`。卡号或测试名写 `'*'` 表示全部。用 `--append <派工卡号>` 代替派工配置可沿用会话。`aigit card watch ls` 查规则，`stop`、`continue`、`drop` 加规则号管理。自动检查需本仓库启用 `aigit daemon install` |
| 给原会话排下一件事 | `aigit card new --append <派工卡号> --goal <新目标> [--plan <步骤>] [--done-when <怎样算做完>]`。可提前排或做完再加，前卡做完并落地后自动在原会话执行，新卡单独记录结果 |
| 一张卡分几个模块，做完一个先落地 | 开卡时写 `--part <名字>=<说明>`（可多个），做完一个运行 `aigit card done --part <名字>`。别的卡用 `--after <卡号>:<名字>` 只等这一个 |
| 在任一台机器跟进派出去的卡 | `aigit card show <卡号> --recent` 看进展，`aigit card say <卡号> --text …` 补话，`aigit card stop <卡号>` 停下，`aigit card continue <卡号> [--say …]` 继续，`aigit card move <卡号> --on <机器>` 交接 |
| 接收派工结果 | 发卡时提示自动回报（`auto_report: true`），就让系统在暂停或结束时通知，别另开后台等待或轮询。需要当场取结果时，用发卡会话执行 `aigit card show <卡号> --ack`，签收这次结果。普通 `show` 只查进度，保留回报 |
| 保存测试或采集读数 | `aigit sample record --object <对象> --scene <场景> --goal <首次目标> --metric <名称:单位=读数,读数> --json`，文档引用返回的 `id`。脚本可用 `aigit sample record --stdin --json`。用 `aigit sample history --object <对象> --json` 查历史，`aigit sample compare <新编号>` 对比上一次。见[采样记录](../../docs/plus/sample.md) |
| 记下这次不修的问题（详见 `aigit-issue` skill） | `aigit issue list` / `aigit issue new <英文短名> --area … --title … --what …` |
| 查任务卡 | `aigit card ls` / `aigit card ls --related <卡号>` / `aigit card show <卡号>` |
| 建/接工作目录 | `aigit connect <路径> [--name <名字>]` |
| 查看状态、未发布改动、冲突、排队与警报 | `aigit status [--no-plugins]` |
| 并入主干 / 写出冲突标记 | `aigit sync` / `aigit merge` |
| 排队原子落地 | `aigit land -m "<说明>" [--no-wait]` |
| 放弃本目录未落地修改（自动留备份） | `aigit abandon` |
| 撤回一次落地 / 退回到某个提交 | `aigit revert <落地提交\|改动号>` / `aigit revert --to <提交>` |
| 查看改动、详情与事件 | `aigit ls [--all]` / `aigit show <改动>` / `aigit events` |

### 按需使用的协作命令

仅在对应场景需要时调用，不作为日常必跑步骤：

| 场景 | 命令 |
|---|---|
| 查文件最近是谁/哪个会话改的 | `aigit who <文件>` |
| 本机查活跃会话、发消息或读写共享约定 | `aigit agent sessions` / `steer` / `queue` / `note` / `context` |

其他可选插件按需运行 `--help` 查看：多机与跨机协作 `aigit multi` / `board` / `message`，相似逻辑自查 `aigit review`，磁盘清理 `aigit disk`。

参数不确定时运行 `aigit --help` 或 `aigit <子命令> --help`；需要程序解析输出时统一加 `--json`，不要解析给人看的中文文本。

## 6. 硬边界

- 主干只往前加，且 `main` 分支与主干自动对齐。**不要用 `git reset --hard` 或强推改写主干**；要回退就用 `aigit revert`，放弃本目录未落地修改用 `aigit abandon`。
- 遇到冲突、被拒或警报，先运行 `aigit status`（必要时 `aigit show <改动>`）按提示处理，不跳过冲突、不静默覆盖他人独有改动。
- 解完冲突标记后运行 `aigit sync` 收尾。
- 遇到 `unfinished_write` 中断提示时，按提示运行 `aigit sync` 或 `aigit sync --recover`，不要手删 `.git/aigit/` 下的状态文件。
- 中心报 `format` 不兼容时停下并告知用户，不要自行跑 `--purge` 清除数据。
