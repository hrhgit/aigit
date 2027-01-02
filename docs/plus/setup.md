# `aigit-setup`：一条命令把一个仓库配好

在一个新仓库里手动配齐 aigit 要依次跑 `aigit init`、每个插件的 `install`、再照各家
agent 宿主的 README 装 hook。中间某一步失败（例如缺少插件程序或宿主插件包），手工配容易
漏掉几步、留下半成品。

`aigit-setup`（作为 `aigit setup` 运行）把这些步骤收成一条幂等、遇错即停、可预览、
可检查、可卸载的命令。它只经命令和 JSON 与 `aigit`、各插件来往，不依赖内核或别的插件代码。

遇到不支持的中心格式，`--check` 在 `center.error` 报 `format`。普通 `setup`、预演和不带 `--purge` 的 `--remove` 都在写入前停止并保留原目录。切换到新版时，运行 `aigit setup --remove --purge` 直接清除旧中心数据、钩子与插件登记，再运行新版 `aigit setup` 重建。Git 工作树和用户文件会保留，旧中心状态不迁移（见[升级与退回](../release.md)）。

已有中心升级程序后，`aigit setup --dry-run` 和 `--check` 均零写入核对共用 `post-commit` 钩子（不触发主干对齐）。`aigit init` 与 `aigit setup` 在钩子中保留稳定软链路径（如 `bin/aigit`），补装缺失钩子、更新过期脚本和执行权限；用户原有钩子保留并串联，串联记录损坏时停止并说明原因，另设 `core.hooksPath` 的仓库跳过（`--check` 记为 `skipped` 且通过）。

## 角色与插件

| 角色 | 默认安装的插件 | 说明 |
|---|---|---|
| `local`（默认） | `agent`、`crosscheck`、`bigfile`、`card`、`mergedriver`、`test`、`issue`、`sample`、`dispatch`、`fix`、`line`、`files`、`keep`、`disk`、`web`、`daemon`、`park` | 一台机器上多个工作目录 |

做好的插件默认都装，2026-12-30 负责人定，只有已冻结和已停用的除外。[后台底座](../plugins/daemon.md)（`daemon`）会给当前用户登记一个登录服务，[停放](park.md)（`park`）靠它续占位。没有 systemd 用户服务的环境（容器、部分 WSL）装不上底座，这两项写明原因后跳过，其余照装，`--check` 也算通过，环境能用了再跑一次 `aigit setup` 就补上。不要登录服务时用 `--skip daemon,park`，整台机器都不要时设环境变量 `AIGIT_NO_SERVICE=1`。

`web` 装上只登记，不起服务。`disk` 装上后，空间紧时会清旧编译缓存。`dispatch` 只在任务卡写明派给谁时启动 agent。

旧的多机方案（`aigit-upstream`）已停用：`--role client`、`--role server` 以及 `--only`/`--skip upstream`
仍明确拒绝（退出码非 0，错误码 `disabled`），并提示改用 `aigit setup --remote <远端>`；
不悄悄跳过，也不降级成单机。多机同步现由 `aigit-multi` 提供，通过 `--remote` 接入（见下节）。

插件接口统一：本机插件均经 `aigit <插件> install`、`uninstall` 和 `status --json`
顶层的 `installed` 字段（以及 `registration` 逐项核对结果）管理。

`aigit setup` 会在保留聚合包默认清单的同时读取用户本地独立插件目录。每个
`~/.local/aigit/plugins/<id>/current.json` 指向的版本都必须有有效的 `plugin.json` 和
`aigit-<id>` 入口。这样安装了 `disk` 独立包后，可以用 `aigit setup --only disk` 启用它，
`aigit setup --check --only disk` 检查它，启用后直接运行 `aigit disk`。独立包入口目录只在
这次 setup 调用插件时加入环境，登记的程序路径指向独立包的稳定入口。

`aigit setup --remove --only disk` 只撤销仓库里的插件登记和配置，独立包文件由
`aigit plugins remove disk` 单独卸载。没有独立清单的名字不会被 setup 解析为插件。

主干上有 `.aigit/config` 的仓库，装哪些插件由仓库定，用 `aigit settings on|off <插件>` 改，对所有机器生效，见[统一设置](settings.md)。`--only` 和 `--skip` 在这样的仓库里报 `managed`。下面讲没有这个文件的仓库。

**增删托管插件（`--skip` / `--only` 与 `--no-skip` / `--no-only`）**：
- 去掉一个或多个内置插件：`aigit setup --skip <插件…>`（逗号分隔或重复传入，可选上表里的名字）；已安装独立包的 ID 也可以传给 `--only <插件…>`（例如 `platform`）。两者互斥。选定结果记入本仓库 `aigit-setup.*` 配置，不再包含的旧托管插件会自动卸载。
- 装回跳过的插件、恢复默认清单：照 git 列表选项的写法用 `aigit setup --no-skip` 清除记住的 `--skip`，用 `aigit setup --no-only` 清除记住的 `--only`。
- 开头一行明示：`aigit setup` 与 `aigit setup --check` 开头一行会照实写出当前记住的 `--skip` / `--only` 清单（没有就不写）。
- 与单独卸载的分工：各插件自己的 `aigit <插件> uninstall` 不改 `aigit-setup.*`；`aigit plugin remove <插件>` 只撤内核插件点而不卸插件自己的 git 配置。若单卸了清单里该有的插件，`aigit setup --check` 会报缺并同时给出两条路：运行 `aigit setup` 补齐，或不想要就运行 `aigit setup --skip <插件>`。

过滤清单或角色变更导致 `agent` 退出托管时，先按 `--remove` 的规则撤掉本仓库的项目级宿主接入，包括已登记的外部宿主。跨仓库共享的全局接入保留。撤除失败时保留原托管清单，修好后重跑同一条命令。已成功撤掉的步骤无需回滚。预演只列影响范围。

### 换安装目录

`aigit.<名字>.program` 由用户指定，优先于安装程序自动写入的 `aigit.<名字>.registered`。仓库内外的显式路径在普通装卸时都保留，指向已删除文件就报错；若确认是旧安装留下的本地标准名 `.program` 键，可运行 `aigit setup --repair` 自动清除并重新登记（自定义非标准包装脚本与仓库外配置仍拒绝覆盖），或用 `git config --local --unset aigit.<名字>.program` 手动解除。`setup` 自己的路径同理。

跨目录升级直接运行新目录里的 `aigit-setup`。`--check` 核对实际分派的程序与版本，`--dry-run` 只列计划。独立包按当前 `plugin.json` 的入口定位，其他安装目标先查 `aigit.pluginPath`，然后查本安装目录和 `PATH`。新版直接启动所选程序，把 `AIGIT_DEFER_PROGRAM` 设为这一个插件的名字，让它先登记插件点，成功后再写入自动路径。安装失败保留原路径，已经写入的插件点可重跑补齐。稳定软链仍指向目标时无需改写。外部宿主的 `aigit-agent.host.<id>.path` 由用户单独管理。

### 升级后恢复自动记录

`aigit setup --check` 会检查插件能否读取已有状态。单查 `aigit setup --check --host codex` 也会检查 Agent 的记录能力。出现格式警报时，先核对受影响目录里的改动。多机服务只能上传已经记录的版本，服务同步成功时，目录里仍可能有积压的文件。

用 `aigit setup --repair --dry-run` 查看范围，再运行 `aigit setup --repair`。插件在自己的数据目录中把不兼容的原文件移进 `incompatible/`。Agent 在下一次收到事件时重新记录，测试插件在空闲时重建状态库。再次运行 `aigit setup --check` 核对结果。

### 仓库共用的设置

`aigit setup` 采用主干上的 `.aigit/config`，里面写着整个仓库共用的检查、测试和提醒设置，盖过本机同名的。初建中心时读作为主干起点的提交。之后主干上的设置变了会自动换上，不用重跑。写法、归属和 `aigit settings` 命令见[统一设置](settings.md)。

非裸仓库都登记 `aigit-setup`。接入工作目录、落地、撤回或主干推进时立即核对设置，后台底座定时核对本机配置与新装的程序。重跑 `aigit setup` 会把原先接收全部事件的登记改为只接收这四类。`--dry-run` 列出要写的文件，`--check` 核对本机用的是不是主干现在这份，整套 `--remove` 撤掉引用，`--purge` 一并清掉生成的文件。

当前 aigit 仓库落地前只登记格式检查 `rustfmt` 和 `gofmt`，只查这次落地改到的文件。编译和测试留到落地以后。

## 多机同步与机器名

传入 `--remote <远端>` 时，`aigit setup` 在装好中心、本机插件和宿主 hook 之后，最后一步通过命令和 JSON 调用 `aigit multi install <远端名>`，把“接上多机同步”并进一条命令（详看 `../multi/usage.md`）：

- **远端名或地址**：`<远端>` 是本机已有的 git 远端名就直接用；是地址（URL、本地路径、`host:path`）时，若没有 `origin` 就执行 `git remote add origin <地址>` 再用 `origin`，若 `origin` 已存在且地址不同则立即停下说清（不覆盖）。
- **同步内容**　`--main-only` 只共用主干，`--no-drafts` 增加现状单和已登记的事实，`--drafts` 还会共享未落地版本。普通远端第一次默认共享草稿，重跑时沿用原选择。用 `--also <远端名>` 增加只拉来源，可重复。变化默认订阅，远端不支持时自动轮询，关掉过的用 `--notify` 再打开。黑板、消息和跨机日志没选过时一并打开。以上选项都与 `--remote` 一起给出，详见 [接入模式](../multi/usage.md)。
- **机器名（`--machine-name <名>`）**：写入本仓库 `aigit.machineName`；不给时沿用已有配置，都没有时默认用主机名，并在输出里说明本机叫什么、怎么改。
- **不降级、分支预检与幂等**：机器上没装 `aigit-multi` 时在动手改仓库前立即停下报错，说明需换成带多机插件的安装包重装，绝不悄悄配成单机。动手建中心前还会核对远端分支：若本机目标分支还没有任何提交（如刚克隆了未出生的空分支）而远端已有其它分支或已接入机器，或本机主分支名与远端已有分支不一致，立即停下说清并不建中心、不造空根提交（只有远端完全为空且本机无提交时才照常起头）。已接上同一远端且无需补配置时重跑跳过；`--dry-run` 列出每一步（含 `git remote add`、写机器名、`aigit multi install`）且不改任何文件。
- **`--check` 核对 `multi`**：仓库已接多机（配置了 `aigit-multi.remote` 或登记了 `multi`）时，`aigit setup --check` 一并核对 `aigit-multi` 的登记与版本，并将其纳入版本一致性检查；没接多机的单机仓库不列出也不报。

## Agent 宿主 hook 与新工作目录自动接入

当生效插件包含 `agent` 时，`aigit setup` 探测 PATH 上已安装的宿主。发现 `claude` 后，
若本仓库尚未登记 Claude Code，安装程序会选择同目录的 `aigit-agent-claude`，预演只读，
实装登记 `aigit-agent.host.claude.path`。已安装 `aigit-agent` 的仓库可用 `aigit setup --host claude`
单独接入，再用 `aigit setup --host claude --check` 核对。详见[Claude Code 安装说明](../../aigit-plus/aigit-agent/hosts/claude/README.md)。

发现 `codex` 后，默认的 `aigit setup` 通过 `aigit-agent-codex` 安装用户级市场和插件。Codex 只支持用户全局安装。`aigit setup --project` 只核对现有安装，已装好时补上仓库登记。全局安装后须在 Codex 审阅和信任八个 hook。详见[Codex 安装说明](../../aigit-plus/aigit-agent/hosts/codex/README.md)。

发现 `agy` 后，安装程序选择同目录的 `aigit-agent-agy`，实装登记 `aigit-agent.host.agy.path` 并按登记路径渲染五条 hook 命令（支持项目级与 `--global`），见[Antigravity 安装说明](../../aigit-plus/aigit-agent/hosts/agy/README.md)。

发现 `dsh` 后，默认的 `aigit setup`（只装这一家用 `aigit setup --host dsh`）选择同目录的 `aigit-agent-dsh`，登记 `aigit-agent.host.dsh.path` 并按 `aigit-setup.dshProfiles`（默认 `headless,web`）安装 profile bundle（按 `AIGIT_AGENT_DSH_PACKAGE`、程序同级 `../hosts/dsh`、源码 `hosts/dsh` 顺序找包）。dsh 只支持用户全局安装。`aigit setup --project` 只核对现有安装，已装好时补上仓库登记。详见[DSH 安装说明](../../aigit-plus/aigit-agent/hosts/dsh/README.md)与[dsh 适配器说明](agent/hosts/dsh/README.md)。

四家随包宿主（Claude Code、Codex、Antigravity、`dsh`）与用户另行登记的额外宿主均不再走内置入口，统一由`aigit-agent host setup` 批量接入（找不到同目录随包程序时报 `host_package_not_found`），见[额外宿主](setup-extra-hosts.md)。**默认启用用户全局范围**。需要只在本仓库启用时使用 `--project`。Claude Code 还可能在用户目录登记本地市场。

`--check --json` 的 `hosts[].scope` 沿用本次检查的判断。`active_scopes` 列出探测到的启用范围，可能包括 `project`、`local` 和 `global`。多目录检查时顶层取并集，各目录看 `dirs[].active_scopes`。没探测到启用范围时省略该字段。多个范围同时启用并不能证明客户端执行了几次 hook。

Claude Code 在每个工作目录依次看 `.claude/settings.local.json`、`.claude/settings.json` 和用户配置。目录内显式停用时，重装和新目录自动接入保留原设置，`--check --project` 点出停用的目录。`--check` 默认核对用户范围。已接通的 `local` 无需再装一份 `project`。列表项缺 `scope` 或 `enabled` 时不能据此卸载，缺项目路径时只用对应层的配置核对。`--remove` 不卸载 `local`。

项目停用、个人在 `local` 启用时，若查不到本地安装，不能靠改写团队的项目设置补齐。反过来，个人停用也不会阻止 `--remove` 卸掉能核实的项目级安装。两种情况下都保留个人设置。

四家随包宿主生成的全局包（`${CLAUDE_CONFIG_DIR:-~/.claude}/aigit-marketplace`、`$CODEX_HOME/aigit-marketplace`、`~/.gemini/config/plugins/aigit-agent`、`$DSH_HOME/aigit-agent-dsh`）均带托管摘要标记：程序路径或版本升级时只要文件未被手改即可原地自升级，旧路径或过期缓存不阻塞 `--remove`；手改、额外用户文件、符号链接与同名外来来源一律保留并拒绝覆盖。Claude 适配程序在本地市场写入十个事件的绝对路径命令，重复缓存项仍阻断安装；`agy` 项目级核对全局安装时只验功能文件（`plugin.json`、`hooks.json`），不因 `README.md`/`logo.svg` 差异报错。

安装、检查、预演和卸载默认使用用户全局范围，等同于显式指定 `--global`。全局卸载会影响共用插件的其他仓库。只操作当前仓库请使用 `--project`，两个范围参数不能同时使用。

| 宿主 | 默认（用户全局） | `--project`（本仓库） |
|---|---|---|
| `claude` | `--scope user`（写入 `~/.claude/settings.json`） | `claude plugin install aigit-agent --marketplace <包> --scope project`（市场名 `aigit`，写入 `.claude/settings.json`） |
| `agy` | `agy plugin install <包>`（写入 `~/.gemini/config/plugins/aigit-agent/`） | 复制插件包到 `.agents/plugins/aigit-agent/`（只比对随包文件，额外文件不触发更新。包内文件缺失、内容不同或被换成软链接时检查不通过；挡在包内路径上又不能证明归属的文件先挪到 `<数据目录>/setup/backup/`，包里没有的文件原样留下） |
| `codex` | `codex plugin marketplace add <包>` + `codex plugin add aigit-agent@aigit`（装后需在 `/hooks` 信任） | 已全局装好时补仓库登记 |
| `dsh` | 经 `aigit-agent-dsh` 对 `aigit-setup.dshProfiles`（默认 `headless,web`）逐个运行 `dsh plugin --profile <name> add <包>` | 已全局装好时补仓库登记 |

围绕多工作目录的三件事：

- **新工作目录自动接入**：非裸仓库含 `agent` 时，`aigit setup` 登记自己到 `aigit.onEvent`
  与 `aigit.status`。此后每次 `aigit connect` 触发 `dir_connected` 时，支持项目范围的宿主会补到新目录，
  已装用户全局的宿主会跳过；失败不挡 `connect`，记入 `<数据目录>/setup/alarms.json`。
- **已有工作目录补装与检查**：从关联工作目录运行也会包含主检出。安装范围包括主检出、执行命令的工作树和 `aigit dirs` 列出的本机目录，按真实路径去重，跳过已删除的目录和其他未接入的 Git 工作树。重跑 `aigit setup --project` 逐个补装本机工作目录。带上 `--check` 可列出缺失或漂移目录，带上 `--remove` 可清理各目录的项目接入。
- **只忽略装上的文件**：项目级安装只把实际要装（或盘上还留着）的宿主生成物写进公共 `info/exclude`
  的标记块（`# aigit-setup start` / `# aigit-setup end`），写成根锚定、已转义的精确路径：`claude` 是
  `/.claude/settings.json`，`agy` 是 `/.agents/plugins/aigit-agent/`。不整棵忽略 `.claude/`、`.agents/`，
  没装宿主就不写块，用户自己的技能、子代理和配置照常被 git 和 `aigit publish` 看见。块外用户自己写的
  行从不改动；已被块外的行忽略或已被 git 跟踪的路径不写。要新加的行若会盖住某个工作树里**原来就看得见**、
  又不是本程序创建的已有文件（用户预先放的 `.claude/settings.json`、手抄的插件文件），这一行就不加，并在
  附注里列出挡住它的文件：`info/exclude` 各工作树共用，没法只忽略其中一处，宁可让别处新生成的同名文件
  也看得见（`aigit disk prune` 因此按“不干净”保留这些目录），等用户自己处理那份文件后重跑补上。
- **改规则前保护已有文件**：要从块里撤掉的行（旧版整棵的 `.claude/`、`.agents/`，不再装的宿主，`--remove`）
  先对所有工作树（`git worktree list`）盘点：现在只因这些行才被忽略的未跟踪文件（如
  `.claude/settings.local.json`），撤掉后会突然被发布，就改成精确行留在块里继续忽略；这些文件删了以后
  那一行在下次运行时跟着撤掉。盘点失败、超过 200 个文件或路径写不成精确规则时，整块保持原样，
  并在步骤附注、`--check` 的 `exclude.held` 里说明原因。只列路径，不输出文件内容。
- **生成物清单**：每个工作目录自己的 git 目录里的 `aigit-generated.json`（格式见 `disk/rules.md`）。默认认领只在从零创建当刻发生；重跑与 `--check` 仅按本地清单和摘要核对（与 `disk` 一致）。安装前就有的、改过的、软链接或别家 owner 登记的文件默认不认领，在附注与 `--check` 的 `unclaimed` 中列出；若确为未跟踪的纯插件配置（如中断或旧版留下的 `.claude/settings.json`），显式运行 `aigit setup --repair` 可安全补认领并同步更新 `info/exclude`（含用户键或额外文件的一律不动）。Claude 同名市场来源无法核实时，项目级实跑或卸载撤销其认领以防 `disk prune` 误删。`agy` 插件目录里不能证明归属且内容不同的文件（含旧版 `hooks.json`）均先挪进 `<数据目录>/setup/backup/` 再写入；包外额外文件原样留下，软链接拒绝写入。卸载只删清单证明归属且未跟踪的文件，`aigit disk prune` 只凭清单删除。
- **不再自动写 `aigit.generated`，自动清理旧版 `aigit-setup.generated`**：`aigit-setup` 不再往公共配置 `aigit.generated` 添加宿主路径（改由目录 `aigit-generated.json` 清单交给 `aigit-disk`）。旧版留下的本地键 `aigit-setup.generated` 会在 `aigit setup` 与 `--remove` 时自动清除（绝不删改 `aigit.generated`），也不再令 `--check` 报错（仅在 `legacy_managed` 与 `notices` 中提示）。用户自行写在 `aigit.generated` 里的所有条目原样保留，覆盖宿主路径的仅作非阻塞提示。
- **安装、重跑、`dir_connected`、`--check`、`--dry-run` 与 `--remove` 共用一份路径计划**：由一次真实宿主探测得出
  要忽略和要认领的路径；预演与实跑走同一个判断，实跑时按当时的盘面重算（`--remove` 的预演在撤
  宿主之前，实跑在撤完之后重新盘点要保护的文件）。

## 汇总与提示

- **宿主一行汇总**：`setup` 与 `--check` 结束输出一行宿主汇总（已接上、未接全、只支持用户全局、
  未找到），接上 `codex` 时注明还需在 `/hooks` 信任。
- **未配测试命令提示**：装了 `test` 但 `configured: false` 时给出一行提示，不算失败。

## 命令与行为

| 命令 | 做什么 |
|---|---|
| `aigit setup [--remote <远端>] [--machine-name <名>] [--skip/--only/--no-skip/--no-only]` | 无中心先 `aigit init`（在非 git 目录或空仓库里自动新建 git 仓库、空提交时会在输出里照实说明分支名与提交号），装本机插件、登记 `dir_connected`，并默认接入用户全局宿主 hook；带 `--project` 时只接入当前仓库，带 `--remote` 时最后接上多机同步；重跑幂等（旧的 `--role client`/`server` 已停用并提示改用 `--remote`） |
| `aigit setup --repair [--dry-run]` | 在 `setup` 基础上补认领未跟踪的纯插件宿主配置并同步 `info/exclude`，同时清除失效的本地标准名 `aigit.<插件>.program`（不触碰用户编辑或自定义脚本） |
| `aigit setup --dry-run [--remote <远端>]` | 只读预览计划与影响文件（零写入、不对齐主干），前置条件不满足时标 `blocked` 并退出 1 |
| `aigit setup --check` | 只读检查中心、主检出钩子（`main_hook`）、插件（接了多机时含 `multi`）、事件登记、各工作目录宿主 hook 与版本一致性 |
| `aigit setup --remove [--purge]` | 反序撤宿主 hook、`info/exclude`、`setup` 登记、插件与配置；`--purge` 才删中心（含就地清除不支持格式的旧中心） |
| `aigit setup --host <id> [--dry-run\|--check\|--remove] [--project\|--global]` | 只接入、预演、检查或移除这一家宿主的原生 hook（默认用户全局，`--project` 改为当前仓库；随包四家与额外宿主均适用），不碰别的宿主、插件和中心（见 [额外宿主](setup-extra-hosts.md)） |
| `aigit setup status [--json]` | 只读报告 `setup` 的 `installed`、`registration`、`alarms`、`held` |
| `aigit setup --version [--json]` | 打印版本号（`--json` 输出 `{"name","version","commit","dirty"}`） |

**遇错即停、不回滚。** 任一步失败立刻停下，后续记为 `not_run`，修好后重跑同一命令补齐。

**`--json` 固定字段**（只加不改）：

- `setup` / `--dry-run` / `--remove`：`ok`、`mode`、`role`、`global`、`changed`、`plugins`、
  `steps[]`、`failed_step`、`error`、`message`、`hint`、`notices`、`host_summary`（有记住的筛选时另带 `only`/`skip`；传 `--remote` / `--machine-name` 时另带 `remote`、`machine_name`）。
- `--check`：`ok`、`mode`、`role`、`configured_role`、`global`、`center`、`main_hook`（健康时省略；含 `ok`、`state`[`skipped`/`missing`/`outdated`/`invalid`]、`why` 与可选 `hooks_path`）、`plugins[]`、
  `hosts[]`（含 `dirs[]`、`missing_dirs[]`）、`versions`、`problems[]`、`dir_hook_registered`、
  `generated`（含 `ok`、`expected`、`missing`、`legacy_managed`、`unowned`；遗留 `aigit-setup.generated` 与用户 `aigit.generated` 宿主路径均记入 `notices` 提示而不阻塞）、`exclude`（含 `ok`、`expected`、`protect` 与可选 `held`）、`unclaimed[]`（`dir`、`path`、`why`：`unrecorded`/`changed`/`not_file`/`other_owner`）、`host_summary`、`notices`（有筛选时另带 `only`/`skip`）。
- 有已登记宿主或探测到随包适配程序时包含一步 `extra-hosts`（带 `extra_hosts[]` 逐家结果），`--check` 的 `hosts[]` 列出随包与额外登记的宿主（均带 `external: true`）。`steps[]` 含 `exclude`、`owned`（`--repair` 时含补认领说明）与 `generated`（有本地 `aigit-setup.generated` 时计划自动清理，否则仅在 `aigit.generated` 含宿主路径时只读跳过）。

## 性能（多工作目录）

`aigit setup --check`、重跑 `aigit setup` 和 `--dry-run` 批量检查各工作目录。

- 四家随包宿主均经 `aigit-agent host setup` v1 交由各自的独立程序核对本机插件包、市场、profile 与各目录设置。不同宿主可并行装卸。写共享忽略块或生成物清单时，先锁住对应资源，再读取最新内容合并。
- **复用一次扫描结果**：`--check` 的宿主明细、`aigit.generated` 核查与末尾 `host_summary` 共用同一份扫描结果；`setup` 幂等重跑与 `--dry-run` 不重查宿主，仅当有目录实际执行了宿主安装时才增量刷新改动过的目录。
- **逐目录并行与只读约束**：`agy` 逐目录检查仅做本地文件比对（0 子进程）；`claude` 命中首次 `plugin list --json` 返回的已登记项目集合且本地 `.claude/settings.json` 启用（无 `settings.local.json` 覆盖）时直接复用，未命中或需要复核的目录经 `aigit-plugin-kit::util::for_each_parallel`（默认并发上限 `MAX_WORKERS = 8`）并行检查并保持原有输出顺序；`--check` 与无改动的目录不起任何写子进程；插件状态与版本探查同步并行。

以下为 Claude 迁出前的历史实测，使用隔离仓库和四家假宿主，原始脚本与数据不在仓库内。

| 场景（N = 80 目录） | 改前耗时（宿主子进程数） | 改后耗时（宿主子进程数） | 加速 |
|---|---|---|---|
| 模拟真实宿主 CLI（0 ms 注入，`--check`） | 5,979 ms（claude 160、agy 160、codex 2） | 112 ms（claude 1、agy 1、codex 1） | 53.2× |
| 模拟真实宿主 CLI（0 ms 注入，重跑 `setup`） | 6,375 ms（claude 161、agy 161、codex 2） | 112 ms（claude 1、agy 1、codex 1） | 56.8× |
| 真实宿主延迟 1/10（50/20/10 ms，`--check`） | 17,616 ms（claude 160、agy 160、codex 2） | 171 ms（claude 1、agy 1、codex 1） | 103.0× |
| 真实宿主延迟 1/10（50/20/10 ms，重跑 `setup`） | 22,173 ms（claude 161、agy 161、codex 2） | 165 ms（claude 1、agy 1、codex 1） | 134.2× |
| 最坏逐目录回退（50/20/10 ms，`--check`） | 13,252 ms（claude 160、agy 160、codex 2） | 683 ms（claude 80 并发、agy 1、codex 1） | 19.4× |

本机单次真实宿主 `plugin list --json` 实测耗时：`claude` 约 525 ms、`agy` 约 200 ms、`codex` 约 116 ms（`dsh` 直接读文件、0 子进程）。优化后剩下的墙钟耗时主要是 1 次 `claude plugin list --json` 与固定 O(1) 的 `aigit`/插件只读探查，不再随目录数增长。

## 配置与测试

配置均存在本地 git 配置（`--local`），均有默认值：`aigit-setup.role`（`local`）、
`aigit-setup.only`、`aigit-setup.skip`、`aigit-setup.plugins`（自动维护）、
`aigit-setup.generated`（历史遗留键，`aigit setup` 与 `--remove` 自动清除且不碰 `aigit.generated`）、
`aigit-setup.dshProfiles`（`headless,web`）。

集成测试在 `aigit-plus/aigit-setup/tests/`（`setup.rs`、`recovery.rs`、`main_hook.rs`、`multi.rs`、`hosts.rs`、`workdirs.rs`、`generated.rs`、`exclude.rs`、`claims.rs`、`scale.rs`、`extra_hosts.rs`、`extra_hosts_scope.rs`、`agy_preserve.rs`、`bundled_global.rs`、`claude_upgrade.rs`、`dsh_external.rs`、`program_refresh.rs`、`program_overrides.rs`、`setup_disk_lifecycle.rs`），覆盖恢复路径（`--repair`、不支持格式 `--remove --purge`）、主检出钩子零写入预览与软链升级、生成物归属与自动清理旧键；回收一侧见 `aigit-plus/aigit-disk/tests/prune_setup.rs`。
