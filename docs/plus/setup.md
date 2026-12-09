# `aigit-setup`：一条命令把一个仓库配好

在一个新仓库里手动配齐 aigit 要依次跑 `aigit init`、每个插件的 `install`、再照各家
agent 宿主的 README 装 hook。中间某一步失败（例如 `aigit upstream install` 因为没配远端
失败），其余插件照样装上，这台机器就悄悄成了“只在本机落地”。

`aigit-setup`（作为 `aigit setup` 运行）把这些步骤收成一条幂等、遇错即停、可预览、
可检查、可卸载的命令。它只经命令和 JSON 与 `aigit`、各插件来往，不依赖内核或别的插件代码。

## 角色与插件

| 角色 | 默认安装的插件 | 说明 |
|---|---|---|
| `local`（默认） | `agent`、`crosscheck`、`bigfile`、`mergedriver`、`test` | 一台机器上多个工作目录 |
| `client` | `upstream`、`agent`、`crosscheck`、`bigfile`、`mergedriver` | 接上游服务器的机器；`plugin:upstream` 排在 `init` 前由 `aigit upstream install` 自动选 `origin`/唯一远端并验证连通，不满足直接停下，绝不降级 |
| `server` | `upstream --server`、`test`、`mergedriver`、`web` | 集中排队、测试与展示的服务器仓库（支持裸仓库）；支持从自动选远端的客户端直接切换，手工配了 `aigit-upstream.remote` 时拒绝 |

插件接口统一：所有插件均经 `aigit <插件> install`（服务器侧 `upstream` 带 `--server`）、
`uninstall` 和 `status --json` 顶层的 `installed`/`role` 字段管理，角色切换与远端校验全交给
`aigit-upstream` 自己完成。`upstream` 排在 `init` 之前确保远端或角色冲突先被拦下；
`local` 角色下显式 `--only upstream` 报错拒绝。

用 `--only <插件…>` 或 `--skip <插件…>`（逗号分隔或重复传入，两者互斥）调整清单。
选定的角色和筛选写入本仓库 `aigit-setup.*` git 配置；切换 `--role` 时默认清旧筛选，
不再包含的旧托管插件自动卸载。

## Agent 宿主 hook 与新工作目录自动接入

当生效插件包含 `agent` 时，`aigit setup` 探测 PATH 上已安装的宿主（`claude`、`codex`、
`agy`、`dsh`），并按顺序查找宿主插件包 `hosts/<家>/`（四家包名与 `displayName` 均为
`aigit-agent`，市场名均为 `aigit`）：

1. 当前程序旁边的 `../hosts/<家>/`（安装包布局，兼容符号链接后的真实路径）；
2. 源码仓库里的 `aigit-plus/aigit-agent/hosts/<家>/`。

两处都找不到且需要安装该宿主时，停下报错并列出已查找路径。**默认只改本仓库，不碰用户全局配置**；
修改用户全局必须显式加 `--global`，执行前在终端明示将改动的文件：

| 宿主 | 默认（本仓库） | `--global`（用户全局） |
|---|---|---|
| `claude` | `claude plugin install aigit-agent --marketplace <包> --scope project`（市场名 `aigit`，写入 `.claude/settings.json`） | `--scope user`（写入 `~/.claude/settings.json`） |
| `agy` | 复制插件包到 `.agents/plugins/aigit-agent/`（文件内容不一致时自动更新） | `agy plugin install <包>`（写入 `~/.gemini/config/plugins/aigit-agent/`） |
| `codex` | 跳过并提示（Codex 插件只支持 `$CODEX_HOME` 全局） | `codex plugin marketplace add <包>` + `codex plugin add aigit-agent@aigit`（装后需在 `/hooks` 信任） |
| `dsh` | 跳过并提示（dsh 插件按 `$DSH_HOME/profiles/<profile>` 全局管理） | 对 `aigit-setup.dshProfiles`（默认 `headless,web`）逐个运行 `dsh plugin --profile <name> add <包>` |

**旧包名自动迁移**：曾按旧名装过 Claude 本地市场 `aigit-local` 或 dsh 包 `aigit-dsh` 的
机器，重跑 `aigit setup`（或 `aigit setup --global`）会自动卸载旧名条目并换到新名
（过渡兼容集中在 `aigit-setup/src/hosts/{claude,dsh}.rs`）。

围绕多工作目录的三件事：

- **新工作目录自动接入**：非裸仓库含 `agent` 时，`aigit setup` 登记自己到 `aigit.onEvent`
  与 `aigit.status`。此后每次 `aigit connect` 触发 `dir_connected` 时自动装上项目级宿主
  hook（已装用户全局则跳过）；失败不挡 `connect`，记入 `<数据目录>/setup/alarms.json`。
- **已有工作目录补装与检查**：重跑 `aigit setup` 逐个补装所有本机工作目录；`--check`
  逐个检查并列出缺失或漂移目录；`--remove` 同步清理所有本机目录。
- **忽略未跟踪目录**：项目级安装把 `.claude/`、`.agents/` 写入公共 `info/exclude`
  （`# aigit-setup start` / `# aigit-setup end` 标记块），`--remove` 只撤自己加的行。

## 汇总与提示

- **宿主一行汇总**：`setup` 与 `--check` 结束输出一行宿主汇总（已接上、未接全、需 `--global`、
  未找到），接上 `codex` 时注明还需在 `/hooks` 信任。
- **未配测试命令提示**：装了 `test` 但 `configured: false` 时给出一行提示，不算失败。

## 命令与行为

| 命令 | 做什么 |
|---|---|
| `aigit setup [--role local\|client\|server]` | 无中心先 `aigit init`，按角色装插件、登记 `dir_connected`、写 `info/exclude` 并接宿主 hook；重跑幂等 |
| `aigit setup --dry-run` | 只读预览计划与影响文件，前置条件不满足时标 `blocked` 并退出 1 |
| `aigit setup --check` | 只读检查中心、插件、事件登记、各工作目录宿主 hook 与版本一致性 |
| `aigit setup --remove [--purge]` | 反序撤宿主 hook、`info/exclude`、`setup` 登记、插件与配置；`--purge` 才删中心 |
| `aigit setup status [--json]` | 只读报告 `setup` 的 `installed`、`alarms`、`held` |
| `aigit setup --version [--json]` | 打印版本号（`--json` 输出 `{"name","version","commit","dirty"}`） |

**遇错即停、不回滚。** 任一步失败立刻停下，后续记为 `not_run`，修好后重跑同一命令补齐。

**`--json` 固定字段**（只加不改）：

- `setup` / `--dry-run` / `--remove`：`ok`、`mode`、`role`、`global`、`changed`、`plugins`、
  `steps[]`、`failed_step`、`error`、`message`、`hint`、`notices`、`host_summary`。
- `--check`：`ok`、`mode`、`role`、`configured_role`、`global`、`center`、`plugins[]`、
  `hosts[]`（含 `dirs[]`、`missing_dirs[]`）、`versions`、`problems[]`、`dir_hook_registered`、
  `host_summary`、`notices`。

## 配置与测试

配置均存在本地 git 配置（`--local`），均有默认值：`aigit-setup.role`（`local`）、
`aigit-setup.only`、`aigit-setup.skip`、`aigit-setup.plugins`（自动维护）、
`aigit-setup.dshProfiles`（`headless,web`）。

集成测试在 `aigit-plus/aigit-setup/tests/`（`setup.rs`、`hosts.rs`、`workdirs.rs`）。
