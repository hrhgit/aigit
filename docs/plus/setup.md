# `aigit-setup`：一条命令把一个仓库配好

在一个新仓库里手动配齐 aigit 要依次跑 `aigit init`、每个插件的 `install`、再照各家 agent 宿主的 README 装 hook。中间某一步失败（例如 `aigit upstream install` 因为没配远端失败），其余插件照样装上，这台机器就悄悄成了“只在本机落地”。

`aigit-setup`（作为 `aigit setup` 运行）把这些步骤收成一条幂等、遇错即停、可预览、可检查、可卸载的命令。它只经命令和 JSON 与 `aigit`、各插件来往，不依赖内核或别的插件的代码。

## 角色与插件

| 角色 | 默认安装的插件 | 说明 |
|---|---|---|
| `local`（默认） | `agent`、`crosscheck`、`bigfile`、`mergedriver`、`test` | 一台机器上多个工作目录 |
| `client` | `upstream`、`agent`、`crosscheck`、`bigfile`、`mergedriver` | 接上游服务器的机器；必须先配 `aigit-upstream.remote`（及对应的 git 远端），未配时在 `plugin:upstream` 立刻停下并说明如何配置，绝不悄悄降级为本机落地 |
| `server` | `upstream --server`、`test`、`mergedriver`、`web` | 集中排队、测试与展示的服务器仓库（支持裸仓库）；已配 `aigit-upstream.remote` 时拒绝 |

插件接口统一：所有插件均通过 `aigit <插件> install`（服务器侧 `upstream` 带 `--server`）、`aigit <插件> uninstall` 和 `aigit <插件> status --json` 顶层的 `installed` 布尔字段管理，不为单个插件开特例（`aigit-web` 已补齐 `install`/`uninstall` 和 `status --json` 的 `installed`；`aigit-agent` 已补齐 `status --json` 的 `installed`）。`upstream` 排在第一位，确保远端或角色冲突在装其他插件前就被拦下；`local` 角色下显式用 `--only upstream` 报错拒绝。

用 `--only <插件…>` 或 `--skip <插件…>`（逗号分隔或重复传入，两者互斥）调整清单。选定的角色和筛选会写入本仓库的 `aigit-setup.*` git 配置，下次直接运行 `aigit setup` 或 `aigit setup --check` / `--remove` 照此执行；切换 `--role` 时默认清除旧角色的 `--only`/`--skip` 筛选，不再包含的旧托管插件会自动卸载。

## Agent 宿主 hook 与新工作目录自动接入

当生效插件包含 `agent` 时，`aigit setup` 探测 PATH 上已安装的宿主（`claude`、`codex`、`agy`、`dsh`），并按以下顺序查找宿主插件包 `hosts/<家>/`：

1. 当前程序旁边的 `../hosts/<家>/`（安装包布局，同时兼容符号链接后的真实路径）；
2. 源码仓库里的 `aigit-plus/aigit-agent/hosts/<家>/`（当前仓库或当前程序祖先目录）。

两处都找不到且需要安装该宿主时，停下报错并列出已查找路径。

**默认只改本仓库，不碰用户全局配置**；修改用户全局必须显式加 `--global`，且执行前会在终端明示将改动的文件：

| 宿主 | 默认（本仓库） | `--global`（用户全局） |
|---|---|---|
| `claude` | `claude plugin install aigit-agent --marketplace <包> --scope project`（写入 `.claude/settings.json`，本地市场登记在 `~/.claude/plugins/`） | `--scope user`（写入 `~/.claude/settings.json`） |
| `agy` | 复制插件包到 `.agents/plugins/aigit-agent/`（文件内容不一致时自动更新） | `agy plugin install <包>`（写入 `~/.gemini/config/plugins/aigit-agent/`） |
| `codex` | 跳过并提示（Codex 插件只支持 `$CODEX_HOME` 全局） | `codex plugin marketplace add <包>` + `codex plugin add aigit-agent@aigit`（装完后需在 `/hooks` 手动信任） |
| `dsh` | 跳过并提示（dsh 插件按 `$DSH_HOME/profiles/<profile>` 全局管理） | 对 `aigit-setup.dshProfiles`（默认 `headless,web`）逐个运行 `dsh plugin --profile <name> add <包>` |

围绕多工作目录的三件事：

- **新工作目录自动接入**：非裸仓库含 `agent` 时，`aigit setup` 把自己登记到 `aigit.onEvent` 和 `aigit.status`。之后每次 `aigit connect` 新建或首次接上已有工作目录、内核发出 `dir_connected` 事件时，`aigit-setup on-event` 按本仓库的 `aigit-setup.*` 配置给该目录装上项目级宿主 hook（若宿主已装在用户全局则跳过）。失败不挡 `aigit connect`，按 `on-event` 规矩返回非 0 以便重试，并记入 `<数据目录>/setup/alarms.json` 经 `aigit setup status --json` 汇总进 `aigit status` 的警报。`aigit setup --remove` 撤掉登记并清理警报。
- **已有工作目录补装与检查**：`aigit setup` 重跑时，对当前工作目录和 `aigit dirs --json` 列出的每个本机目录逐个补装项目级 hook（已装好跳过）；`--check` 也逐个目录检查，缺少或版本漂移的目录全部列出并退出 1；`--remove` 同步清理所有本机目录里的项目级 hook。
- **忽略未跟踪目录**：项目级安装时，把 `.claude/`、`.agents/` 写入 `$(git rev-parse --git-common-dir)/info/exclude`（所有工作目录共用，不改仓库里的 `.gitignore`），用 `# aigit-setup start` / `# aigit-setup end` 注释行标出；已在 `info/exclude` 或已被 git 跟踪的条目不动。`--remove` 只撤掉标记块内自己加的行。

## 汇总与提示

- **宿主一行汇总**：`aigit setup` 结束与 `--check` 均输出一行宿主汇总：已接上哪几家、哪几家未接全、哪几家要 `--global` 才能接（`codex`、`dsh`）、哪几家本机未找到；接上 `codex` 时照实注明装完还需在 `/hooks` 里手动信任。
- **未配测试命令提示**：装了 `test` 但 `aigit test status --json` 报告 `configured: false`（尚未配 `aigit-test.cmd` 或分块命令）时，在 `setup` 与 `--check` 里给出一行提示（说明落地后不会跑测试以及如何配 `git config aigit-test.cmd`），不算失败。

## 命令与行为

| 命令 | 做什么 |
|---|---|
| `aigit setup [--role local\|client\|server]` | 无中心时先 `aigit init`（可带 `--main <分支>`），按角色装插件、登记 `dir_connected` 钩子、写 `info/exclude` 并给所有本机工作目录接宿主 hook；重跑幂等 |
| `aigit setup --dry-run` | 只读预览每一步计划与影响的文件，不建仓库、不写配置、不触发宿主副作用；前置条件不满足时标为 `blocked` 并退出 1 |
| `aigit setup --check` | 只读检查中心、各插件 `status --json` 与 PATH、`setup` 事件登记、所有本机工作目录的宿主 hook、以及 `--version --json` 版本一致性 |
| `aigit setup --remove [--purge]` | 反序撤各目录宿主 hook、撤 `info/exclude` 标记块与 `setup` 事件登记、调各插件 `uninstall`、清 `aigit-setup.*` 配置；加 `--purge` 才删中心 |
| `aigit setup status [--json]` | 只读报告 `setup` 自身的事件登记状态（`installed`）与新目录接入失败警报（`alarms`、`held`），供 `aigit status` 汇总 |
| `aigit setup --version [--json]` | 打印版本号（加 `--json` 输出统一的 `{"name","version","commit","dirty"}`） |

**遇错即停、不回滚。** 任一步失败立刻停止，输出失败步骤、原因、修复建议，以非 0 退出码结束；后续步骤记为 `not_run` 不再执行，已完成步骤保留，修好后重跑同一条命令接着做完。

**`--json` 固定字段**（字段只加不改，供 `aigit upstream deploy` / `connect` 等调用）：

- `setup` / `--dry-run` / `--remove`：`ok`、`mode`（`setup` / `dry_run` / `remove` / `remove_dry_run`）、`role`、`global`、`changed`、`plugins`、`steps[]`、`failed_step`、`error`、`message`、`hint`、`notices`、`host_summary`。
- `--check`：`ok`、`mode`（`check`）、`role`、`configured_role`、`global`、`center`、`plugins[]`、`hosts[]`（含多目录 `dirs[]` 与 `missing_dirs[]`）、`versions`、`problems[]`、`dir_hook_registered`、`host_summary`、`notices`。

## 配置

均存在本仓库本地 git 配置（`--local`）中，不写配置也能按默认运行：

| 配置 | 默认 | 意思 |
|---|---|---|
| `aigit-setup.role` | `local` | 仓库角色：`local`、`client` 或 `server` |
| `aigit-setup.only` | 不写 | 只管理这些插件（逗号分隔，与 `skip` 互斥） |
| `aigit-setup.skip` | 不写 | 跳过角色默认清单里的这些插件（逗号分隔） |
| `aigit-setup.plugins` | 自动维护 | 上次 `aigit setup` 生效的插件清单，供改配置重跑时卸载不再需要的插件 |
| `aigit-setup.dshProfiles` | `headless,web` | `--global` 时给 `dsh` 安装/卸载的 profile 列表（逗号分隔） |

## 测试

集成测试在 `aigit-plus/aigit-setup/tests/`（默认级）：`setup.rs` 测三种角色、重跑不变、补齐、遇错即停、`--dry-run`、`--only`/`--skip`、`--remove`/`--purge` 与 `--version --json`；`hosts.rs` 测四家假宿主、项目级与 `--global`、`../hosts/` 查找与版本不一致；`workdirs.rs` 测 `dir_connected` 自动接入新目录（含失败进 `aigit status` 警报且不挡 `connect`）、已有目录重跑补装与 `--check` 检出、`info/exclude` 写入与撤销、宿主汇总与未配 `aigit-test.cmd` 提示。
