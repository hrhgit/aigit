# 外部宿主的登记与批量装卸（v1）

`aigit-agent host setup` 供安装程序在目标仓库调用。每次从标准输入读一个 JSON 对象，读到 EOF 后处理，在标准输出写一行 JSON。协议版本（`1`）独立于 `aigit` 的内核接口。

完整外部宿主协议（正向 `host hook`、回执与反向 `wake`）见 [host-wire.md](host-wire.md)，`aigit setup` 集成与 `--host <id>` 见 [../setup-extra-hosts.md](../setup-extra-hosts.md)，可执行参考适配器见 [demo-host](../../../aigit-plus/aigit-agent/examples/demo-host/README.md)。

## 选程序

在项目仓库里显式登记适配程序。路径含空格时按所用终端的规则加引号。

```sh
git config --local aigit-agent.host.demo.path /opt/demo/aigit-agent-demo
```

宿主名匹配 `[a-z][a-z0-9-]{0,47}`，不再保留内置宿主名。四家随包宿主（`claude`、`codex`、`agy`、`dsh`）均经本协议调用各自登记的独立程序 `aigit-agent-claude`、`aigit-agent-codex`、`aigit-agent-agy` 和 `aigit-agent-dsh`；其中 `codex` 与 `dsh` 只支持 `global`，`claude` 与 `agy` 同时支持 `project` 与 `global`。`aigit-agent hosts --json` 列出四家随包宿主名，`aigit-agent hosts --emit-matchers` 通过同目录随包程序的 `metadata` 子命令读取过滤规则。

每个宿主在仓库本地配置中只能有一个值，须为可执行文件的 UTF-8 绝对路径。仅按登记的原路径选程序，重复值、路径丢失、目录或不可执行文件都会报错。即使 `PATH` 上有同名文件，也请先恢复原程序或更正登记。

登记只选择程序。安装和移除原生 hook 均保留该登记。若要撤掉整个外部包，先按下面的协议移除它的接入，确认成功后再由登记者执行 `git config --local --unset-all aigit-agent.host.demo.path`。

## 安装程序发给 `aigit-agent`

```json
{"version":1,"op":"plan","scope":"project","dirs":["/work/a","/work/b"],"hosts":["demo"]}
```

上例字段必填。`dirs` 逐项使用原始绝对路径，`dirs` 和 `hosts` 各自去重后再传。`hosts` 为空时取仓库里的全部额外登记，按宿主名排序。显式选取时按请求顺序返回。空登记配空选择会成功返回空列表。

首次预演随包程序时，安装程序可在 `plan` 请求附带 `candidates`，按宿主名提供待登记的绝对路径。`aigit-agent` 只接受同目录下与随包清单一致的程序，拒绝覆盖已有登记。预演不写配置；实装由安装程序先行登记再发单次 `install` 请求，仅在 `aigit-agent` 返回 `written: false`（未写入前预检失败）时回滚该候选登记。

`scope` 为 `project` 或 `global`。全局操作须由调用方明确指定 `global`，且宿主包声明支持该范围。两种范围都从当前仓库的本地登记选程序。

| `op` | `aigit-agent` 调用适配器的顺序 | `installed` | `changed` |
|---|---|---|---|
| `plan` | 只读 `plan` | 当前状态 | 安装会否改变 |
| `install` | 加宿主锁复核登记，单次调用 `install` | 执行后应为 `true` | 实际是否改变 |
| `check` | 只读 `check` | 当前状态 | 只读检查为 `false` |
| `remove_plan` | 只读 `remove_plan` | 当前状态 | 移除会否改变 |
| `remove` | 加宿主锁复核登记，单次调用 `remove` | 执行后应为 `false` | 实际是否改变 |

同一仓库里，同一宿主的装卸操作持宿主锁串行执行。这样，新目录自动接入和手动安装同时发生时，后来的操作能看到前一次写下的归属记录。等待超过 10 秒报错，可稍后重试。不同宿主仍能并行。单独预演和检查不创建锁文件。跨仓库共享的全局配置由适配器自行协调。

会改写仓库共享 `<git-common-dir>/info/exclude` 的适配器（任何语言）必须遵守同一资源锁约定：先在锁外完成 Git 查询与工作树扫描，写入前对规范化公共目录下的 `<canon_common_dir>/aigit-info-exclude.lock` 取排他文件锁（Unix `flock` / Windows 整文件 `LockFileEx`，拒绝符号链接并核对 inode，超时 3 秒明确报错），在锁内重读最新 `info/exclude`、保留用户内容与其他管理者标记块、合并本方标记块并原子替换；若需重跑 Git 规划，必须先释放该锁再重算重试。只读 `plan`、`check`、`remove_plan` 不创建该锁文件。锁顺序固定为 `aigit-agent-host-<id>.lock` →（可选宿主全局锁）→ `aigit-info-exclude.lock`。

一次成功预演的返回示例

```json
{"version":1,"ok":true,"hosts":[{"id":"demo","ok":true,"message":"可以安装","items":[{"dir":"/work/a","installed":false,"changed":true,"message":"将写入 hook"},{"dir":"/work/b","installed":true,"changed":false,"message":"已安装"}],"scopes":["project"],"affects":[".demo-host/aigit-agent.json"]}]}
```

`aigit-agent` 按宿主并行处理，每个步骤把整批目录一次交给一家。每家成功结果的 `items` 逐项对应 `dirs`，`aigit-agent` 按原路径核对并恢复请求顺序；同时透传适配器声明的 `scopes`（仅含 `project`/`global`），当适配器返回了非空 `affects` 时再追加可选字段 `affects`（去重、保序；旧包未返回时不输出该字段），并透传可选的 `notices`。`notices` 是对象数组，每项含非空 `code` 和 `message`，用于宿主特有的人工操作或后续提示；`aigit-agent` 不解释 `code`，安装程序按通用提示展示。执行结果使用适配器报告的实际改动。

一家失败时，该项含 `id`、`ok:false`、`written`（布尔值：`false` 表示尚未开始写入即在预检阶段拒绝，`true` 表示已开始写入或无法排除写入）、说明原因和处理办法的 `message` 以及空 `items`，其他宿主的结果一并返回。请求格式或仓库配置读取出错时，返回 `{"version":1,"ok":false,"message":"错误说明","hosts":[]}`。顶层 `ok` 为 `true` 时退出码为 0，为 `false` 时退出码非零，调用方在两种情况下都应读取标准输出。

## `aigit-agent` 发给适配器

`aigit-agent` 在同一当前目录直接启动登记的绝对路径，唯一参数为 `setup`。每步使用一个进程。标准输入是一份以换行结束的 JSON，随后关闭。`id` 是当前宿主，`program` 是本次选定的绝对路径。

```json
{"version":1,"op":"plan","scope":"project","dirs":["/work/a","/work/b"],"id":"demo","program":"/opt/demo/aigit-agent-demo"}
```

成功时退出码为 0，标准输出只写一个 JSON 对象。`message` 用字符串，`scopes` 列出支持的范围（仅允许 `project`、`global`），`wake` 的两个布尔值都要明确给出。`affects` 为可选字符串数组，用于声明本次范围下会改动的目标路径（每项须非空且不含空字节）。`notices` 为可选对象数组，每项为 `{"code":"...","message":"..."}`，两个字段都必须非空。

```json
{"version":1,"id":"demo","ok":true,"message":"可以安装","items":[{"dir":"/work/a","installed":false,"changed":true,"message":"将写入 hook"},{"dir":"/work/b","installed":true,"changed":false,"message":"已安装"}],"scopes":["project"],"wake":{"can_wake":false,"checks_idle":false},"affects":[".demo-host/aigit-agent.json"]}
```

适配器遇到不支持的范围或其他错误时应返回 `ok:false`、说明原因和修复办法的 `message`（可选 `written: false|true` 标明是否已开始写入；省略时 `aigit-agent` 在写操作上保守按 `true` 处理）并以非零码退出。`aigit-agent` 对每步核对版本、宿主名、范围、能力和逐目录结果。安装或移除取得宿主锁后重新核对登记路径，单次执行并在执行后复核每个目录的目标状态。

每次 `setup` 调用限时 60 秒（要运行宿主自己的安装命令，Windows 版 Claude 装卸一次约 7 秒；叫醒、转话和查询仍是 5 秒）、单帧上限 4 MiB，包含写入、读完输出及等待退出。`aigit-agent` 同时读写管道，超时终止该进程组并回收直接子进程。适配器同步回调同层扩展点会收到带调用关系的递归错误。执行中断或返回结果校验失败时，先用 `check` 核对现场，再按需重试。

原生 hook 应使用请求里的 `program` 绝对路径。适配器负责只改自己的配置项，保护混写的私密配置，按归属证据移除自己的生成物。缺少归属证据的文件保留在原处。装卸要能重跑，预演与检查只读。
