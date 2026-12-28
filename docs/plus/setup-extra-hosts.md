# `aigit setup` 与额外宿主

四家随包宿主（`claude`、`codex`、`agy`、`dsh`）与用户另行登记的额外宿主均已统一为宿主适配器，全部经 `aigit-agent host setup` v1 交给 `aigit-agent` 执行（`aigit-agent` 不再保留内置宿主）：随包四家在 `PATH` 上发现对应宿主 CLI 时可自动发现同目录适配程序（见[主文档](setup.md)），别的宿主由用户自己登记适配程序，`setup` 不认识具体是哪一家。`aigit-agent` 选程序、调用适配器，原生文件的归属也由适配器和共用清单规则处理。选择和调用规则见[扩展点设计](../plan-local/extensions.md)。

## 登记

```sh
git config --local aigit-agent.host.<id>.path /绝对路径/aigit-agent-<id>
```

- `<id>` 只能是小写 `[a-z][a-z0-9-]{0,47}`，不再保留内置宿主名。四家随包宿主（`claude`、`codex`、`agy`、`dsh`）均经独立宿主协议接入，安装程序可以自动发现同目录的随包适配程序（`aigit-agent-<id>`）。
- `setup` 和 `aigit-agent` 共用[登记读取规则](../../aigit-plus/aigit-agent/host-kit/src/lib.rs)。`setup` 一次读取仓库登记，按登记顺序汇总，`aigit-agent` 核对程序是否存在且可执行。同一名字有多个路径就报告重复登记，`--check` 的 `program` 留空，不选最后一条。
- 没有登记且没有待接入的随包程序时，不启动 `aigit-agent`。
- 安装、卸载额外宿主的原生 hook 都不改这条登记，也不动别的宿主。整套 `--remove` 也保留登记。

## 哪条命令调 `aigit-agent`

管着 `agent` 的仓库里，以下命令按表批量处理已登记宿主。首次接入随包程序时，预演用 `candidates` 提供路径，实装先核对并登记，见[装卸协议](agent/host-setup.md)。`dirs` 依次包含主检出、当前工作树及 `aigit dirs` 列出的本机目录，按真实路径去重，跳过已删除的目录，传递绝对路径。默认 `scope` 为 `global`，显式加 `--project` 时才使用 `project`，`--global` 可作为全局范围的显式写法。

| 命令 | `op` | `hosts` |
|---|---|---|
| `aigit setup`（含 `--only agent`） | `install` | `[]`（所有登记） |
| `aigit setup --dry-run` | `plan` | `[]` |
| `aigit setup --check` | `check` | `[]` |
| `aigit setup --remove --dry-run` | `remove_plan` | `[]` |
| `aigit setup --remove` | `remove` | `[]` |
| 上面任一条加 `--host <id>` | 同上 | `["<id>"]` |
| `dir_connected`（新工作目录） | `install`，`scope` 为 `project`，`dirs` 只有新目录 | `[]` |

表中的 `[]` 表示本批包含全部登记。若随包程序只支持全局，项目级操作会把它从项目批次中排除，并显式列出其余宿主。空批次直接跳过。项目安装和检查只读探测已有全局接入，项目卸载和新目录接入跳过全局操作。额外登记的其他宿主仍按请求范围核验。

每批请求写进 `aigit-agent` 的标准输入（`{"version":1,"op":…,"scope":…,"dirs":[…],"hosts":[…]}`），回答从标准输出读一行 JSON。预演首次随包程序时带 `candidates` 只读核对；实装时直接登记并走单次 `install` 批次，仅在 `aigit-agent` 以结构化字段 `written: false` 确认未写入前预检失败时撤回该候选项的登记，免去额外往返。

## 怎样算成功

`aigit-agent` 的回答要逐条核对，对不上的不当成功：

- 回答不是协议 JSON（旧版 `aigit-agent` 不认 `host setup`、输出别的东西），或 `version` 不是 1：错误码为 `host_setup_unsupported`，要升级 `aigit-agent`。
- 顶层 `ok` 和退出码必须一致（`ok:true` 时退出码为 0）。顶层报失败却没有哪一家失败，或同一家出现两次，或返回了没请求的宿主，错误码为 `host_setup_protocol`。顶层失败且 `hosts` 为空时，错误码为 `host_setup_failed`，并带上 `aigit-agent` 给的说明。
- 每家单独算：成功的一家必须给出 `items`，和请求的 `dirs` 一一对应，顺序相同、路径原样不变。`install` 后每个目录都要 `installed:true`，`remove` 后都要 `installed:false`。若 `aigit-agent` 返回了可选的 `scopes`（仅允许 `project`/`global` 且须包含本次请求范围）、`affects`（每项须为非空、无空字节的字符串）或 `notices`（每项含非空 `code` 和 `message`），一并核对并透传。旧版 `aigit-agent` 省略这些字段时保持兼容。对不上的、登记了却没返回结果的，都记成这一家失败，别家照常。
- 只读的 `plan`、`remove_plan` 里，`changed` 表示“将改变”，`installed` 是当前状态。

## 步骤与 JSON

额外宿主只核对请求的范围。`hosts[].active_scopes` 和 `dirs[].active_scopes` 仅在该范围探测到已安装时列出它。适配器声明的 `scopes` 表示支持的范围，不能据此推断另一范围也启用了。

- 安装、预演、卸载各多一步，`id` 为 `extra-hosts`，`kind` 为 `extra_hosts`（卸载时为 `extra_hosts_uninstall`）。这一步的 `extra_hosts[]` 照原样列出每家的结果（`id`、`ok`、`message`、`items[]`，以及适配器/`aigit-agent` 返回时的可选字段 `scopes`、`affects`），`note` 是一行一家的汇总。
- 影响范围披露（`steps[].affects` 与终端输出）：优先使用适配器明确声明的 `affects` 路径（多宿主时按 `<id>：<路径>` 标注）。全局范围实跑安装或卸载（含 `--host <id>`，默认范围或显式加 `--global`）时，调用 `aigit-agent` 前会先在终端明示 `即将修改用户全局配置（…）：由外部宿主适配器自行管理（具体路径以适配器返回为准，可先用 --dry-run 预览）`，执行后若有实际改动也在步骤下方渲染 `影响：…`；全局范围预演（`--dry-run` / `--remove --dry-run`，默认范围或显式加 `--global`）在计划变更时渲染 `影响：…` 且严格只读。未返回 `affects` 的旧包或旧 `aigit-agent` 在全局范围下只如实写明 `用户全局配置（<id> 未声明具体路径）`（多宿主为 `<id>：用户全局配置（未声明具体路径）`），绝不凭空捏造路径。
- 预演时，有将改变的项记 `planned`，没有就记 `skip`；任何一家失败或 `aigit-agent` 整体出错记 `blocked`，命令退出 1。实跑时，成功记 `done`，`changed` 为是否有目录实际改变。
- 一家失败时，这一步和整个命令都失败，错误码为 `extra_host_failed`，`message` 列出失败的各家及原因；失败项全为合法宿主名时，`hint` 按本次范围给出 `aigit setup [--project|--global] --host <id>`（卸载时为 `--remove [--project|--global] --host <id>`）逐家重跑命令；若包含非法宿主名的登记，则提示先在本地 git 配置里移除或改名登记再重跑 `aigit setup`（或 `--remove`，全局范围可保留 `--global`），不拼不可执行的 `--host` 命令（`--check` 同理）。其他家的结果仍在 `extra_hosts[]` 里，已经做了的改动计入 `changed`。
- 安装时这一步排在 `exclude`、`generated` 检查和生成物清单（`owned`）之后；卸载时排在生成物清单核对之后、`exclude`/`setup:on-event` 和撤插件之前（全局范围整套卸载时，已登记的项目级随包宿主会先以 `extra-hosts:project:<id>` 撤项目级接入）。照 `setup` 遇错即停的规矩，后面的步骤记为 `not_run`，修好后重跑同一条命令补齐。
- `--check` 时每家是 `hosts[]` 里的一项（各家均带 `external: true`）：`program` 是登记的路径，`dirs[]` 和 `missing_dirs[]` 来自 `aigit-agent` 的 `items`。`supports_project` 严格以适配器返回的 `scopes` 是否包含 `project` 为准（旧版 `aigit-agent` 未返回 `scopes` 时，仅当本次以 `project` 范围成功才为 `true`，失败或 `--global` 下为 `false`，不会把仅支持全局的宿主误报为 `supports_project: true`）。没接全或 `aigit-agent` 出错都计入 `problems`，`ok` 为假（仅支持全局的随包宿主 `codex`、`dsh` 在项目级检查下未装时进 `needs_global` 提示而非失败）。宿主汇总把接全的放进 `connected`，其余放进 `incomplete`。

## 只处理一家：`--host <id>`

`aigit setup --host <id>` 默认使用用户全局范围，可以和 `--dry-run`、`--check`、`--remove`、`--project` 或 `--global` 组合，只对这一家调 `aigit-agent`，请求里 `hosts` 为 `["<id>"]`（四家随包宿主与用户另行登记的宿主均适用）。它不建中心、不装插件、不碰别的宿主，`--remove --host` 也不撤插件、配置和中心。报告里只有 `extra-hosts` 这一步；`--check --host` 的 `plugins[]` 为空，`ok` 只看这一家。

`<id>` 格式不对时报 `usage`（不再有保留的内置宿主名）。需要调用适配器且本仓库没有登记、也找不到随包候选时，报 `host_not_registered` 并给出登记命令。这两种情况都不起 `aigit-agent`。`--host` 不能和 `--only`、`--skip`、`--no-only`、`--no-skip`、`--role`、`--remote`、`--machine-name`、`--main`、`--purge` 同用。

## 新工作目录

`dir_connected` 更新共享 `info/exclude` 与生成物清单后，把所有已登记且支持项目级的宿主（跳过仅支持全局的随包宿主 `codex`、`dsh`）与这批新目录一次交给 `aigit-agent` `install`。某家失败时，给每个新目录各记一条警报（`host` 为这一家的 `<id>`），进 `aigit status`，不挡 `connect`。之后 `aigit setup --project` 或 `aigit setup --project --host <id>` 办成时，清掉这家在这些目录上的警报。

## 文件归属

用户另行登记的额外宿主其原生文件由适配器自己保护和认领，`setup` 不把它们写进 `info/exclude`、`aigit.generated` 或生成物清单，回收程序也不会按 `setup` 的依据删除（随包项目级宿主 `claude`、`agy` 的 `info/exclude` 与 `aigit-generated.json` 仍按[主文档](setup.md)规则管理）。适配器不支持所请求的范围时（例如只支持 `global`，却显式用 `--project` 调用），`aigit-agent` 会报这一家失败，`setup` 原样报出，不会降级成别的范围。

## 测试

`aigit-plus/aigit-setup/tests/extra_hosts.rs` 用假 `aigit-agent` 测试以下情形：无登记时不起 `aigit-agent`、按 `--host` 拒绝；一条命令预演零写入、安装幂等、检查；部分失败及逐家重跑；从关联工作树运行覆盖主检出、跳过已删除目录与纯裸仓行为；非法 id 失败提示不拼不可执行的 `--host` 命令（含 `dsh` 作为外部宿主）；旧 `aigit-agent`、非协议输出、`ok` 与退出码矛盾、目录对不上；`--remove --host` 只撤一家，整套 `--remove` 撤全部；`dir_connected` 接新目录、失败警报及重跑清除。`aigit-plus/aigit-setup/tests/extra_hosts_scope.rs` 使用真实 `aigit`、`aigit-setup`、`aigit-agent` 与独立宿主适配程序黑盒测试仅支持全局、已支持项目级（含双范围）及未返回 `affects` 的旧包，验证 `supports_project`、拒绝不支持范围且不隐式切全局、`--global` 预演只读与影响范围披露。随包仅全局宿主的端到端测试在 `aigit-plus/aigit-setup/tests/bundled_global.rs`（`codex`）与 `aigit-plus/aigit-setup/tests/dsh_external.rs`（`dsh`）。协议核对、提示、影响范围汇总与目录枚举的单元测试分别在 `src/ext_hosts.rs`、`src/ext_hosts_steps.rs`、`src/repo.rs`。
