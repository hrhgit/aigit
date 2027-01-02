# `aigit setup` 与额外宿主

四家随包宿主的安装逻辑在 [setup](../../aigit-plus/aigit-setup/src/native/)。其他宿主按仓库登记独立程序，见[第五家示例](../../aigit-plus/aigit-agent/examples/demo-host/README.md)。

## 登记

```sh
git config --local aigit-agent.host.demo.path /绝对路径/aigit-agent-demo
aigit setup --project --host demo
aigit setup --project --host demo --check
```

名字用小写 `[a-z][a-z0-9-]{0,47}`，避开四个内置名字。安装程序检查重复、缺失和不可执行的路径。额外宿主的路径由用户管理，卸载后仍保留登记。

## 装卸

安装程序调用登记程序的 `setup` 子命令，标准输入是一条含 `version: 1`、`op`、`scope` 和 `dirs` 的 JSON。预演、安装、核对、预演卸载和卸载依次用 `plan`、`install`、`check`、`remove_plan`、`remove`。回答包括 `version`、`id`、`ok`、`message`、`scopes`、`affects` 和对应各目录的 `items`，逐目录核对 `dir`、`installed`、`changed`、`message`。见[示例实现](../../aigit-plus/aigit-agent/examples/demo-host/demo_host/setup.py)。

## 步骤与 JSON

额外宿主只核对请求的范围。`hosts[].active_scopes` 和 `dirs[].active_scopes` 仅在该范围探测到已安装时列出它。适配器声明的 `scopes` 表示支持的范围，不能据此推断另一范围也启用了。

- 安装、预演、卸载各多一步，`id` 为 `extra-hosts`，`kind` 为 `extra_hosts`（卸载时为 `extra_hosts_uninstall`）。这一步的 `extra_hosts[]` 照原样列出每家的结果（`id`、`ok`、`message`、`items[]`，以及适配器/`aigit-agent` 返回时的可选字段 `scopes`、`affects`），`note` 是一行一家的汇总。
- 影响范围披露（`steps[].affects` 与终端输出）：优先使用适配器明确声明的 `affects` 路径（多宿主时按 `<id>：<路径>` 标注）。全局范围实跑安装或卸载（含 `--host <id>`，默认范围或显式加 `--global`）时，调用 `aigit-agent` 前会先在终端明示 `即将修改用户全局配置（…）：由外部宿主适配器自行管理（具体路径以适配器返回为准，可先用 --dry-run 预览）`，执行后若有实际改动也在步骤下方渲染 `影响：…`；全局范围预演（`--dry-run` / `--remove --dry-run`，默认范围或显式加 `--global`）在计划变更时渲染 `影响：…` 且严格只读。未返回 `affects` 的旧包或旧 `aigit-agent` 在全局范围下只如实写明 `用户全局配置（<id> 未声明具体路径）`（多宿主为 `<id>：用户全局配置（未声明具体路径）`），绝不凭空捏造路径。
- 预演时，有将改变的项记 `planned`，没有就记 `skip`；任何一家失败或安装程序整体出错记 `blocked`，命令退出 1。实跑时，成功记 `done`，`changed` 为是否有目录实际改变。
- 一家失败时，这一步和整个命令都失败，错误码为 `extra_host_failed`，`message` 列出失败的各家及原因；失败项全为合法宿主名时，`hint` 按本次范围给出 `aigit setup [--project|--global] --host <id>`（卸载时为 `--remove [--project|--global] --host <id>`）逐家重跑命令；若包含非法宿主名的登记，则提示先在本地 git 配置里移除或改名登记再重跑 `aigit setup`（或 `--remove`，全局范围可保留 `--global`），不拼不可执行的 `--host` 命令（`--check` 同理）。其他家的结果仍在 `extra_hosts[]` 里，已经做了的改动计入 `changed`。
- 安装时这一步排在 `exclude`、`generated` 检查和生成物清单（`owned`）之后；卸载时排在生成物清单核对之后、`exclude`/`setup:on-event` 和撤插件之前（全局范围整套卸载时，已登记的项目级随包宿主会先以 `extra-hosts:project:<id>` 撤项目级接入）。照 `setup` 遇错即停的规矩，后面的步骤记为 `not_run`，修好后重跑同一条命令补齐。
- `--check` 时每家是 `hosts[]` 里的一项（各家均带 `external: true`）：`program` 是登记的路径，`dirs[]` 和 `missing_dirs[]` 来自适配器的 `items`。`supports_project` 严格以适配器返回的 `scopes` 是否包含 `project` 为准（旧版 `aigit-agent` 未返回 `scopes` 时，仅当本次以 `project` 范围成功才为 `true`，失败或 `--global` 下为 `false`，不会把仅支持全局的宿主误报为 `supports_project: true`）。没接全或 `aigit-agent` 出错都计入 `problems`，`ok` 为假（仅支持全局的随包宿主 `codex`、`dsh` 在项目级检查下未装时进 `needs_global` 提示而非失败）。宿主汇总把接全的放进 `connected`，其余放进 `incomplete`。

## 只处理一家：`--host <id>`

`aigit setup --host <id>` 默认使用用户全局范围，可以和 `--dry-run`、`--check`、`--remove`、`--project` 或 `--global` 组合，只对选中的一家执行安装操作。它不建中心、不装插件、不碰别的宿主，`--remove --host` 也不撤插件、配置和中心。报告里只有 `extra-hosts` 这一步；`--check --host` 的 `plugins[]` 为空，`ok` 只看这一家。

`<id>` 格式不对时报 `usage`。需要调用适配器且本仓库没有登记、也找不到随包候选时，报 `host_not_registered` 并给出登记命令。这两种情况都不起 `aigit-agent`。`--host` 不能和 `--only`、`--skip`、`--no-only`、`--no-skip`、`--role`、`--remote`、`--machine-name`、`--main`、`--purge` 同用。

## 新工作目录

`dir_connected` 更新共享 `info/exclude` 与生成物清单后，把所有已登记且支持项目级的宿主（跳过仅支持全局的随包宿主 `codex`、`dsh`）与这批新目录逐家交给安装程序执行 `install`。某家失败时，给每个新目录各记一条警报（`host` 为这一家的 `<id>`），进 `aigit status`，不挡 `connect`。之后 `aigit setup --project` 或 `aigit setup --project --host <id>` 办成时，清掉这家在这些目录上的警报。

## 文件归属

用户另行登记的额外宿主其原生文件由适配器自己保护和认领，`setup` 不把它们写进 `info/exclude`、`aigit.generated` 或生成物清单，回收程序也不会按 `setup` 的依据删除（随包项目级宿主 `claude`、`agy` 的 `info/exclude` 与 `aigit-generated.json` 仍按[主文档](setup.md)规则管理）。适配器不支持所请求的范围时（例如只支持 `global`，却显式用 `--project` 调用），`aigit-agent` 会报这一家失败，`setup` 原样报出，不会降级成别的范围。
