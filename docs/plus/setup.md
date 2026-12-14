# `aigit-setup`：一条命令把一个仓库配好

在一个新仓库里手动配齐 aigit 要依次跑 `aigit init`、每个插件的 `install`、再照各家
agent 宿主的 README 装 hook。中间某一步失败（例如缺少插件程序或宿主插件包），手工配容易
漏掉几步、留下半成品。

`aigit-setup`（作为 `aigit setup` 运行）把这些步骤收成一条幂等、遇错即停、可预览、
可检查、可卸载的命令。它只经命令和 JSON 与 `aigit`、各插件来往，不依赖内核或别的插件代码。

遇到不支持的中心格式，`--check` 在 `center.error` 报 `format`。预演、安装和卸载（含 `--purge`）都会在写入前停止，原目录和用户文件保留。若建中心时中断、只留下空库，可用 `aigit init` 补齐。需要新中心时，在独立的 Git 克隆里运行 `aigit setup`，详见[升级与退回](../release.md)。

已有中心升级程序后，运行 `aigit setup --dry-run` 可以预览共用 `post-commit` 钩子的变化。`aigit setup` 会补装缺失的钩子、更新过期脚本和执行权限。已有用户钩子会保留并串联，串联记录损坏时停止并说明原因。另设 `core.hooksPath` 的仓库跳过这一步。

## 角色与插件

| 角色 | 默认安装的插件 | 说明 |
|---|---|---|
| `local`（默认） | `agent`、`crosscheck`、`bigfile`、`mergedriver`、`test` | 一台机器上多个工作目录 |

旧的多机方案（`aigit-upstream`）已停用：`--role client`、`--role server` 以及 `--only`/`--skip upstream`
仍明确拒绝（退出码非 0，错误码 `disabled`），并提示改用 `aigit setup --remote <远端>`；
不悄悄跳过，也不降级成单机。多机同步现由 `aigit-multi` 提供，通过 `--remote` 接入（见下节）。

插件接口统一：本机插件均经 `aigit <插件> install`、`uninstall` 和 `status --json`
顶层的 `installed` 字段（以及 `registration` 逐项核对结果）管理。

**增删托管插件（`--skip` / `--only` 与 `--no-skip` / `--no-only`）**：
- 去掉一个或多个插件：`aigit setup --skip <插件…>`（逗号分隔或重复传入，可选 `agent`、`crosscheck`、`bigfile`、`mergedriver`、`test`、`web`）；只装某几个用 `--only <插件…>`（两者互斥）。选定结果记入本仓库 `aigit-setup.*` 配置，不再包含的旧托管插件会自动卸载。
- 装回跳过的插件、恢复默认清单：照 git 列表选项的写法用 `aigit setup --no-skip` 清除记住的 `--skip`，用 `aigit setup --no-only` 清除记住的 `--only`。
- 开头一行明示：`aigit setup` 与 `aigit setup --check` 开头一行会照实写出当前记住的 `--skip` / `--only` 清单（没有就不写）。
- 与单独卸载的分工：各插件自己的 `aigit <插件> uninstall` 不改 `aigit-setup.*`；`aigit plugin remove <插件>` 只撤内核插件点而不卸插件自己的 git 配置。若单卸了清单里该有的插件，`aigit setup --check` 会报缺并同时给出两条路：运行 `aigit setup` 补齐，或不想要就运行 `aigit setup --skip <插件>`。

过滤清单或角色变更导致 `agent` 退出托管时，先按 `--remove` 的规则撤掉本仓库的项目级宿主接入，包括已登记的外部宿主。跨仓库共享的全局接入保留。撤除失败时保留原托管清单，修好后重跑同一条命令。已成功撤掉的步骤无需回滚。预演只列影响范围。

### 换安装目录

`aigit.<名字>.program` 由用户指定，优先于安装程序自动写入的 `aigit.<名字>.registered`。仓库内外的显式路径在装卸时都保留，指向已删除文件就报错。旧版本留下的 `.program` 也按显式路径处理。用 `git config --show-origin aigit.agent.program` 确认来源，确定是旧安装留下的本地键后才用 `git config --local --unset aigit.agent.program` 解除固定。`setup` 自己的路径同理。

跨目录升级直接运行新目录里的 `aigit-setup`。`--check` 核对实际分派的程序与版本，`--dry-run` 只列计划。安装目标先查 `aigit.pluginPath`，然后查本安装目录和 `PATH`。新版直接启动所选程序，把 `AIGIT_DEFER_PROGRAM` 设为这一个插件的名字，让它先登记插件点，成功后再写入自动路径。安装失败保留原路径，已经写入的插件点可重跑补齐。稳定软链仍指向目标时无需改写。外部宿主的 `aigit-agent.host.<id>.path` 由用户单独管理。

## 多机同步与机器名

传入 `--remote <远端>` 时，`aigit setup` 在装好中心、本机插件和宿主 hook 之后，最后一步通过命令和 JSON 调用 `aigit multi install <远端名>`，把“接上多机同步”并进一条命令（详看 `../multi/usage.md`）：

- **远端名或地址**：`<远端>` 是本机已有的 git 远端名就直接用；是地址（URL、本地路径、`host:path`）时，若没有 `origin` 就执行 `git remote add origin <地址>` 再用 `origin`，若 `origin` 已存在且地址不同则立即停下说清（不覆盖）。
- **机器名（`--machine-name <名>`）**：写入本仓库 `aigit.machineName`；不给时沿用已有配置，都没有时默认用主机名，并在输出里说明本机叫什么、怎么改。
- **不降级、分支预检与幂等**：机器上没装 `aigit-multi` 时在动手改仓库前立即停下报错，说明需用带 `--with-multi` 的安装包重装，绝不悄悄配成单机。动手建中心前还会核对远端分支：若本机目标分支还没有任何提交（如刚克隆了未出生的空分支）而远端已有其它分支或已接入机器，或本机主分支名与远端已有分支不一致，立即停下说清并不建中心、不造空根提交（只有远端完全为空且本机无提交时才照常起头）。已接上同一远端时重跑跳过；`--dry-run` 列出每一步（含 `git remote add`、写机器名、`aigit multi install`）且不改任何文件。
- **`--check` 核对 `multi`**：仓库已接多机（配置了 `aigit-multi.remote` 或登记了 `multi`）时，`aigit setup --check` 一并核对 `aigit-multi` 的登记与版本，并将其纳入版本一致性检查；没接多机的单机仓库不列出也不报。

## Agent 宿主 hook 与新工作目录自动接入

当生效插件包含 `agent` 时，`aigit setup` 探测 PATH 上已安装的宿主。发现 `claude` 后，
若本仓库尚未登记 Claude Code，安装程序会选择同目录的 `aigit-agent-claude`，预演只读，
实装登记 `aigit-agent.host.claude.path`。已安装底座的仓库可用 `aigit setup --host claude`
单独接入，再用 `aigit setup --host claude --check` 核对。详见[Claude Code 安装说明](../../aigit-plus/aigit-agent/hosts/claude/README.md)。

发现 `codex` 后，`aigit setup --global --host codex` 通过 `aigit-agent-codex` 安装用户级市场和插件。已全局安装时，在别的仓库运行项目级 `aigit setup` 即可核对并补登记。全局安装后须在 Codex 审阅和信任八个 hook。详见[Codex 安装说明](../../aigit-plus/aigit-agent/hosts/codex/README.md)。

发现 `agy` 后，安装程序选择同目录的 `aigit-agent-agy`，实装登记 `aigit-agent.host.agy.path` 并按登记路径渲染五条 hook 命令（支持项目级与 `--global`），见[Antigravity 安装说明](../../aigit-plus/aigit-agent/hosts/agy/README.md)。

发现 `dsh` 后，`aigit setup --global --host dsh`（或 `aigit setup --global`）选择同目录的 `aigit-agent-dsh`，登记 `aigit-agent.host.dsh.path` 并按 `aigit-setup.dshProfiles`（默认 `headless,web`）安装 profile bundle（按 `AIGIT_AGENT_DSH_PACKAGE`、程序同级 `../hosts/dsh`、源码 `hosts/dsh` 顺序找包）。已全局安装时，在别的仓库运行项目级 `aigit setup` 即可只读核对并补登记，见[DSH 安装说明](../../aigit-plus/aigit-agent/hosts/dsh/README.md)与[dsh 适配器说明](agent/hosts/dsh/README.md)。

四家随包宿主（Claude Code、Codex、Antigravity、`dsh`）与用户另行登记的额外宿主均不再走内置入口，统一由底座 `aigit-agent host setup` 批量接入（找不到同目录随包程序时报 `host_package_not_found`），见[额外宿主](setup-extra-hosts.md)。**默认只启用本仓库的 hook**。Claude Code 还可能在用户目录登记本地市场。

`--check --json` 的 `hosts[].scope` 沿用本次检查的判断。`active_scopes` 列出探测到的启用范围，可能包括 `project`、`local` 和 `global`。多目录检查时顶层取并集，各目录看 `dirs[].active_scopes`。没探测到启用范围时省略该字段。多个范围同时启用并不能证明客户端执行了几次 hook。

Claude Code 在每个工作目录依次看 `.claude/settings.local.json`、`.claude/settings.json` 和用户配置。目录内显式停用时，重装和新目录自动接入保留原设置，`--check` 点出停用的目录。`--check --global` 单独核对用户范围。已接通的 `local` 无需再装一份 `project`。列表项缺 `scope` 或 `enabled` 时不能据此卸载，缺项目路径时只用对应层的配置核对。`--remove` 不卸载 `local`。

项目停用、个人在 `local` 启用时，若查不到本地安装，不能靠改写团队的项目设置补齐。反过来，个人停用也不会阻止 `--remove` 卸掉能核实的项目级安装。两种情况下都保留个人设置。

Claude 适配程序在 `${CLAUDE_CONFIG_DIR:-~/.claude}/aigit-marketplace` 生成本地市场，十个事件的命令均使用已登记的绝对路径。若已有同名市场、已装插件或客户端缓存，先核对来源和 hook 命令。无法确认时停止，保留原配置。请核对市场、更新插件并重开会话，再用 `--check` 复查。

全局启用必须显式加 `--global`，执行前在终端明示将改动的文件。

| 宿主 | 默认（本仓库） | `--global`（用户全局） |
|---|---|---|
| `claude` | `claude plugin install aigit-agent --marketplace <包> --scope project`（市场名 `aigit`，写入 `.claude/settings.json`） | `--scope user`（写入 `~/.claude/settings.json`） |
| `agy` | 复制插件包到 `.agents/plugins/aigit-agent/`（只比对随包文件，额外文件不触发更新。包内文件缺失、内容不同或被换成软链接时检查不通过；挡在包内路径上又不能证明归属的文件先挪到 `<数据目录>/setup/backup/`，包里没有的文件原样留下） | `agy plugin install <包>`（写入 `~/.gemini/config/plugins/aigit-agent/`） |
| `codex` | 已全局装好时补仓库登记，否则提示 `--global` | `codex plugin marketplace add <包>` + `codex plugin add aigit-agent@aigit`（装后需在 `/hooks` 信任） |
| `dsh` | 已全局装好时补仓库登记，否则提示 `--global`（按 `$DSH_HOME/profiles/<profile>` 全局管理） | 经 `aigit-agent-dsh` 对 `aigit-setup.dshProfiles`（默认 `headless,web`）逐个运行 `dsh plugin --profile <name> add <包>` |

围绕多工作目录的三件事：

- **新工作目录自动接入**：非裸仓库含 `agent` 时，`aigit setup` 登记自己到 `aigit.onEvent`
  与 `aigit.status`。此后每次 `aigit connect` 触发 `dir_connected` 时自动装上项目级宿主
  hook（已装用户全局则跳过）；失败不挡 `connect`，记入 `<数据目录>/setup/alarms.json`。
- **已有工作目录补装与检查**：从关联工作目录运行也会包含主检出。安装范围包括主检出、执行命令的工作树和 `aigit dirs` 列出的本机目录，按真实路径去重，跳过已删除的目录和其他未接入的 Git 工作树。重跑 `aigit setup` 逐个补装所有本机工作目录；`--check` 逐个检查并列出缺失或漂移目录；`--remove` 同步清理所有本机目录。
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
- **生成物清单**：每个工作目录自己的 git 目录里的 `aigit-generated.json`（格式见 `disk/rules.md` 的“生成物的依据”）。
  认领只在安装当刻发生，凭先后不凭内容：装宿主前记下各目标路径的底子，只有**原来不存在**（或仍和清单里
  本程序记的一样）的路径，装完是普通文件、内容也确是插件写的样子（`claude` 配置只有 `aigit-agent` 自己的键，
  `agy` 文件和插件包逐字节相同）才记下。安装前就有的文件——哪怕是 `{}`、只有 `$schema`、手写停用的
  `aigit-agent`、自己定义的 `aigit` 市场、和插件写的一模一样的配置或插件文件——装好后改过的、软链接、
  上层目录是软链接的，都不认领。安装前先撤销目标路径上失效的记录，重装时即使写回原有字节也不会恢复旧归属。
  Claude 的同名市场换了来源后，`--check` 和预演只报告，项目级重装或卸载才撤销失效记录。`disk` 按磁盘上的清单核对，
  不查询宿主市场。别的生成者在清单里记的条目不碰。没认领的文件在步骤附注和 `--check`
  的 `unclaimed` 里列出路径和原因。`agy` 插件目录里安装前就有、内容和插件包一样的文件不动也不认领；挡在
  包内路径上又不能证明归属的先挪进 `<数据目录>/setup/backup/` 再写；插件目录或它的上层是软链接时停下说明，
  不往里写也不往里走。卸载只删清单证明归属、没改过且未被 git 跟踪的文件，目录空了才删目录；`claude` 的配置
  由宿主自己去掉本插件的键，卸载前归本程序、卸载后只剩空壳的才删。没有清单依据的旧安装一律保留并报原因，
  重新认领要用户先删掉那份文件再装。`aigit disk prune` 只凭清单删这些文件。
- **不再自动写 `aigit.generated`，旧版 `aigit-setup.generated` 只报告并保全**：`aigit-setup` 不再往本仓库 `aigit.generated`
  （公共约定，见 `../plugins/conventions.md`）自动添加宿主配置路径（`.claude/settings.json`、
  `.agents/plugins/aigit-agent/`），改由各工作目录自己的 `aigit-generated.json` 清单交给
  `aigit-disk` 独立识别。遇到旧版遗留的 `aigit-setup.generated` 时，不再自动迁移或清除，
  也不删除 `aigit.generated` 中任何条目：`aigit setup`、`--dry-run` 与 `--remove` 仅以跳过步骤报告并原样保留，
  `dir_connected` 不改动这两项配置，`--check` 将 `generated.ok` 标为假并计入 `problems`，提示核对本地 git 配置后手动清理或改用新克隆。
  普通用户的 `aigit.generated` 条目（含自定义路径及用户自行登记的宿主路径）绝不删除、也不当作旧状态报错；
  其中覆盖宿主路径的条目仅作非阻塞提示（`aigit-disk` 回收这些路径时仍要求目录生成物清单作证）。
- **安装、重跑、`dir_connected`、`--check`、`--dry-run` 与 `--remove` 共用一份路径计划**：由一次真实宿主探测得出
  要忽略和要认领的路径；预演与实跑走同一个判断，实跑时按当时的盘面重算（`--remove` 的预演在撤
  宿主之前，实跑在撤完之后重新盘点要保护的文件）。

## 汇总与提示

- **宿主一行汇总**：`setup` 与 `--check` 结束输出一行宿主汇总（已接上、未接全、需 `--global`、
  未找到），接上 `codex` 时注明还需在 `/hooks` 信任。
- **未配测试命令提示**：装了 `test` 但 `configured: false` 时给出一行提示，不算失败。

## 命令与行为

| 命令 | 做什么 |
|---|---|
| `aigit setup [--remote <远端>] [--machine-name <名>] [--skip/--only/--no-skip/--no-only]` | 无中心先 `aigit init`（在非 git 目录或空仓库里自动新建 git 仓库、空提交时会在输出里照实说明分支名与提交号），装本机插件、登记 `dir_connected`、写 `info/exclude` 并接宿主 hook；带 `--remote` 时最后接上多机同步；重跑幂等（旧的 `--role client`/`server` 已停用并提示改用 `--remote`） |
| `aigit setup --dry-run [--remote <远端>]` | 只读预览计划与影响文件（含 `git remote add`、写机器名、`multi install`），前置条件不满足时标 `blocked` 并退出 1 |
| `aigit setup --check` | 只读检查中心、插件（接了多机时含 `multi`）、事件登记、各工作目录宿主 hook 与版本一致性 |
| `aigit setup --remove [--purge]` | 反序撤宿主 hook、`info/exclude`、`setup` 登记、插件与配置；`--purge` 才删中心 |
| `aigit setup --host <id> [--dry-run\|--check\|--remove] [--global]` | 只接入、预演、检查或移除这一家宿主的原生 hook（随包四家与额外宿主均适用），不碰别的宿主、插件和中心（见 [额外宿主](setup-extra-hosts.md)） |
| `aigit setup status [--json]` | 只读报告 `setup` 的 `installed`、`registration`、`alarms`、`held` |
| `aigit setup --version [--json]` | 打印版本号（`--json` 输出 `{"name","version","commit","dirty"}`） |

**遇错即停、不回滚。** 任一步失败立刻停下，后续记为 `not_run`，修好后重跑同一命令补齐。

**`--json` 固定字段**（只加不改）：

- `setup` / `--dry-run` / `--remove`：`ok`、`mode`、`role`、`global`、`changed`、`plugins`、
  `steps[]`、`failed_step`、`error`、`message`、`hint`、`notices`、`host_summary`（有记住的筛选时另带 `only`/`skip`；传 `--remote` / `--machine-name` 时另带 `remote`、`machine_name`）。
- `--check`：`ok`、`mode`、`role`、`configured_role`、`global`、`center`、`plugins[]`、
  `hosts[]`（含 `dirs[]`、`missing_dirs[]`）、`versions`、`problems[]`、`dir_hook_registered`、
  `generated`（含 `ok`、`expected`、`missing`、`legacy_managed`、`unowned`：仍有旧版遗留
  `aigit-setup.generated` 时 `ok` 为假并计入 `problems`，只报告并保全；仅有用户登记在
  `aigit.generated` 的宿主路径 `unowned` 时只进 `notices` 提示不算失败）、`exclude`（含 `ok`、`expected`、`protect`，盘点不了时另带
  `held`；块与路径计划不一致时 `ok` 为假并计入 `problems`）、`unclaimed[]`（没被认领的宿主文件，每项
  `dir`、`path`、`why`：`unrecorded`（没有本程序创建它的记录）/ `changed`（装好后改过）/ `not_file`
  （软链接或路径经过软链接）/ `other_owner`（别的生成者记的），只提示不算失败）、`host_summary`、
  `notices`（有记住的筛选时另带 `only`/`skip`）。
- 有已登记宿主或探测到随包适配程序时包含一步 `extra-hosts`（带 `extra_hosts[]` 逐家结果），`--check` 的 `hosts[]` 列出随包与额外登记的宿主（各家均带 `external: true`）；没有登记且无随包候选时不出现 `extra-hosts`。
- `steps[]` 里与文件归属有关的步骤：`exclude`（附注列出要保护的已有文件或保持原规则的原因）、
  `owned`（核对生成物清单、去掉不再相符的条目，附注列出未认领文件）、`generated`（仅在有旧版遗留
  `aigit-setup.generated` 或 `aigit.generated` 中含宿主路径需报告时出现，始终只读跳过并保留原配置，预演、实跑与 `--remove` 一致）；项目级宿主卸载步骤（`extra-hosts`）
  附注列出撤完后留下、没有本程序创建依据的宿主文件。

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
`aigit-setup.generated`（历史遗留键，旧版 `aigit-setup` 曾用来记录写入 `aigit.generated` 的条目，新版只报告并保留，不再自动迁移或清除）、
`aigit-setup.dshProfiles`（`headless,web`）。

集成测试在 `aigit-plus/aigit-setup/tests/`（`setup.rs`、`multi.rs`、`hosts.rs`、`workdirs.rs`、`generated.rs`、`exclude.rs`、`claims.rs`、`scale.rs`、`extra_hosts.rs`、`extra_hosts_scope.rs`、`agy_preserve.rs`、`bundled_global.rs`、`claude_upgrade.rs`、`dsh_external.rs`、`program_refresh.rs`、`program_overrides.rs`、`setup_disk_lifecycle.rs`）。
程序登记刷新与自定义覆盖场景：`program_refresh.rs`（非软链跨目录升级前后检查、只读预演、刷新 `aigit.<插件>.registered` 与 `aigit.setup.registered`、新目录接入、删旧恢复、旧 PATH 下直调新版与稳定软链对照）、`program_overrides.rs`（第三方插件、额外宿主显式 path、自定义包装、`aigit.pluginPath`、独立目录与全局覆盖保留，以及版本不一致与损坏自定义配置反例）。
文件归属相关的场景：`claims.rs`（安装前就有、看起来和插件写的一样的 `claude` 配置与 `agy` 同名文件，以及装好后
改过的，重跑、检查、卸载都不认领、不删、不强行忽略；别的生成者的清单条目不碰；软链接的插件目录不写不走）、
`exclude.rs`（无宿主时技能可见并能发布、只忽略精确路径、替换旧整棵规则前跨工作树保护私密文件、盘点有歧义时
保持原规则）、`hosts.rs`（用户原有的 `claude` 配置只增删自己的键、保持可见，本次从零创建的空壳删掉；`agy` 插件
目录里的未知文件留下、改过的先备份）、`generated.rs`（不再向 `aigit.generated` 写入宿主路径，对旧版遗留
`aigit-setup.generated` 只报告并保全、不再自动迁移或清除，普通用户 `aigit.generated` 不误删不当旧状态，
覆盖纯自定义项、用户宿主路径、旧版半装、无宿主、跳过 `agent`、`--global`、`dir_connected`、卸载与 `--check`）；回收一侧见 `aigit-plus/aigit-disk/tests/prune_setup.rs`。
