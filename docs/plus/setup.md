# `aigit-setup`：一条命令把一个仓库配好

在一个新仓库里手动配齐 aigit 要依次跑 `aigit init`、每个插件的 `install`、再照各家 agent 宿主的 README 装 hook。中间某一步失败（例如 `aigit upstream install` 因为没配远端失败），其余插件照样装上，这台机器就悄悄成了“只在本机落地”。

`aigit-setup`（作为 `aigit setup` 运行）把这些步骤收成一条幂等、遇错即停、可预览、可检查、可卸载的命令。它只经命令和 JSON 与 `aigit`、各插件来往，不依赖内核或别的插件的代码。

## 角色与插件

| 角色 | 默认安装的插件 | 说明 |
|---|---|---|
| `local`（默认） | `agent`、`crosscheck`、`bigfile`、`mergedriver`、`test` | 一台机器上多个工作目录 |
| `client` | `upstream`、`agent`、`crosscheck`、`bigfile`、`mergedriver` | 接上游服务器的机器；必须先配 `aigit-upstream.remote`（及对应的 git 远端），未配时在 `plugin:upstream` 立刻停下并说明如何配置，绝不悄悄降级为本机落地 |
| `server` | `upstream --server`、`test`、`mergedriver`、`web` | 集中排队、测试与展示的服务器仓库（支持裸仓库）；已配 `aigit-upstream.remote` 时拒绝 |

几点边界：

- `upstream` 在 `client` / `server` 角色里排在第一位，确保远端或角色冲突在装其他插件前就被拦下。
- `local` 角色下显式用 `--only upstream` 会报错拒绝（`upstream` 只用于 `client` 或 `server`）。
- `aigit-web` 目前只有 `start`/`stop`/`status`，没有 `install`/`uninstall` 子命令；`aigit setup --role server` 会校验 `aigit-web` 在 PATH 上并经 `aigit plugin add web --status` 登记到 `aigit.status`（提示按需运行 `aigit web start`），`--remove` 时若服务在跑先 `aigit web stop` 再撤登记。

用 `--only <插件…>` 或 `--skip <插件…>`（逗号分隔或重复传入，两者互斥）调整清单。选定的角色和筛选会写入本仓库的 `aigit-setup.*` git 配置，下次直接运行 `aigit setup` 或 `aigit setup --check` / `--remove` 照此执行；切换 `--role` 时默认清除旧角色的 `--only`/`--skip` 筛选，不再包含的旧托管插件会自动卸载。

## Agent 宿主 hook

当生效插件包含 `agent` 时，`aigit setup` 探测 PATH 上已安装的宿主（`claude`、`codex`、`agy`、`dsh`），并按以下顺序查找宿主插件包 `hosts/<家>/`：

1. 当前程序旁边的 `../hosts/<家>/`（安装包布局，同时兼容符号链接后的真实路径）；
2. 源码仓库里的 `aigit-plus/aigit-agent/hosts/<家>/`（当前仓库或当前程序祖先目录）。

两处都找不到且需要安装该宿主时，停下报错并列出已查找路径。

**默认只改本仓库，不碰用户全局配置**；修改用户全局必须显式加 `--global`，且执行前会在终端明示将改动的文件：

| 宿主 | 默认（本仓库） | `--global`（用户全局） |
|---|---|---|
| `claude` | `claude plugin install aigit-agent --marketplace <包> --scope project`（写入 `.claude/settings.json`，本地市场登记在 `~/.claude/plugins/`） | `--scope user`（写入 `~/.claude/settings.json`） |
| `agy` | 复制插件包到 `.agents/plugins/aigit-agent/`（文件内容不一致时自动更新） | `agy plugin install <包>`（写入 `~/.gemini/config/plugins/aigit-agent/`） |
| `codex` | 跳过并提示（Codex 插件只支持 `$CODEX_HOME` 全局） | `codex plugin marketplace add <包>` + `codex plugin add aigit-agent@aigit`（提示在 `/hooks` 审阅信任） |
| `dsh` | 跳过并提示（dsh 插件按 `$DSH_HOME/profiles/<profile>` 全局管理） | 对 `aigit-setup.dshProfiles`（默认 `headless,web`）逐个运行 `dsh plugin --profile <name> add <包>` |

## 命令与行为

| 命令 | 做什么 |
|---|---|
| `aigit setup [--role local\|client\|server]` | 无中心时先 `aigit init`（可带 `--main <分支>`），按角色装插件并接宿主 hook；重跑时已装好跳过、缺失补齐、漂移覆盖 |
| `aigit setup --dry-run` | 只读预览每一步计划与影响的文件，不建仓库、不写配置、不触发宿主副作用；前置条件不满足时标为 `blocked` 并退出 1 |
| `aigit setup --check` | 只读检查中心、各插件登记与 PATH、宿主 hook、以及 `aigit` 与各插件的 `--version --json` 版本一致性（尚不支持 JSON 版本输出的程序报“版本未知”不报错；已知版本不一致时报错退出 1） |
| `aigit setup --remove [--purge]` | 反序撤宿主 hook、调各插件 `uninstall`、清 `aigit-setup.*` 配置；默认保留中心，加 `--purge` 才删除 `.git/aigit/`、`refs/aigit/*` 与 aigit 装入的 git 钩子（并恢复 `.aigit-orig` 备份） |
| `aigit setup --version [--json]` | 打印版本号（加 `--json` 输出统一的 `{"name","version","commit","dirty"}`） |

**遇错即停、不回滚。** 任一步失败立刻停止，输出失败步骤、原因、修复建议，以非 0 退出码结束；后续步骤记为 `not_run` 不再执行，已完成步骤保留，修好后重跑同一条命令接着做完。

**`--json` 固定字段**（字段只加不改，供 `aigit upstream deploy` / `connect` 等调用）：

- `setup` / `--dry-run` / `--remove`：`ok`、`mode`（`setup` / `dry_run` / `remove` / `remove_dry_run`）、`role`、`global`、`changed`、`plugins`、`steps[]`（`id`、`kind`、`target`、`status`、`changed`、`command`、`affects`、`note`、`error`、`message`、`hint`）、`failed_step`、`error`、`message`、`hint`。
- `--check`：`ok`、`mode`（`check`）、`role`、`configured_role`、`global`、`center`、`plugins[]`、`hosts[]`、`versions`（含 `consistent`、`expected`、`aigit`、`setup`、`plugins`、`mismatches`、`unknown`）、`problems[]`。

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

集成测试在 `aigit-plus/aigit-setup/tests/`（默认级）：`setup.rs` 测三种角色（含裸服务器仓库）、重跑不变、缺一步补齐、缺程序时遇错即停与恢复、`--dry-run` 不动手、`--only`/`--skip` 持久化与变更清理、`--remove`/`--purge` 与 `--version --json`；`hosts.rs` 用隔离 PATH 上的假 `claude`/`agy`/`codex`/`dsh` 测项目级与 `--global` 行为、`../hosts/` 查找与缺失报错、以及 `--version --json` 版本不一致识别，不碰真实全局配置。
