# 多机插件接口 v1

`aigit-multi` 负责向 Git 远端问、拉、推，维护现状单并推进主干。版本、通用事实、主干检查和本机推进前的准备通过本机程序交接。接口只用命令和 JSON，Rust 和 Go 实现可复用 `aigit-pro/aigit-multi-kit` 中各自的库。`aigit-versions` 和 `aigit-server` 用 Go 编译，`aigit-multi` 使用 Rust 库。安装包从工作区选择可执行程序，新增提供方无须重编 `aigit-multi`。

本机命令用 v1，机器间现状单用[格式 2](remote.md#现状单)。升级时所有机器和读单子的服务一起切换。旧单报 `format`，保留原数据。

## 登记和调用

| 本机 Git 配置 | 可用值 | 操作 |
|---|---|---|
| `aigit-multi.drafts` | `v1:<名字>`，默认 `v1:versions`，`off` 停用 | `offer` 和 `receive`，各一家 |
| `aigit-multi.fact.<名字>` | `v1:publish`、`v1:receive` 或 `v1:both` | 发方写本机引用，收方处理 `receive`。多家可并存 |
| `aigit-multi.check` | `v1:<名字>` 或 `off`，默认关闭 | `check`，一家汇总本机要求的全部检查 |
| `aigit-multi.beforeAdvance.<名字>` | `v1` 或 `v1:required` | `before-advance`，由本机插件登记，多家可并存 |

版本、事实和检查由仓库统一定。本机还登记 `aigit-multi.fact.test` 和 `aigit-multi.fact.settings`。`fact.<名字>` 写 `off` 等于没登记。[统一设置](../plus/settings.md)

同一个插件可以独立收发多份事实。`aigit multi status --json` 报 `fact_aliases: true` 时，登记值末尾可加 `:<插件名>`。例如 `aigit-multi.fact.test-jobs = v1:both:test` 使用 `refs/aigit/facts/test-jobs`，调用本机 `aigit-test multi-facts`，在刷新和接收时附上 `"name":"test-jobs"`。省略插件名时沿用原请求格式。

名字由小写字母、数字和连字符组成，首字符为字母或数字。按本机插件定位规则和安装目录找 `aigit-<名字>`。程序在仓库的公共 Git 目录里运行，可通过 `AIGIT_EXE` 调用本机中心。版本、事实和检查共用 `aigit-<名字> multi-facts --json`，推进前的命令见本页末节。

`multi-facts` 从标准输入读一个 JSON 对象，标准输出写一个对象。成功须退出 0，回显 `protocol: 1` 和相同的 `op`。失败带 `ok: false`、`error` 和 `message`。未知协议、缺程序或答复不匹配会报错。`message`、`detail` 只给人看。

```json
{"protocol":1,"op":"receive","machine":"本机号","main":"本机主干提交号","sources":{"来源机器号":"该插件的 blob 对象号"}}
```

```json
{"ok":true,"protocol":1,"op":"receive","result":"settled"}
```

示例中的机器号实际为完整 32 位十六进制串，提交和对象号为完整 Git 对象号。交接允许重复，收方按对象、主干和本机配置判定是否还需处理。程序与同步轮共用 `aigit-multi.remoteTimeout` 的单次时限。

## 通用事实

1. 提供方在本机写不可变的 Git blob，用 `git update-ref refs/aigit/facts/<名字> <对象号>` 整份替换。停发可删除自己的本机引用或撤掉发布能力。
2. `aigit-multi` 只读取本机授权发布的引用。现状单的 `facts.<名字>` 记录完整 blob 号，`fact_parts.<名字>` 按顺序列出分块提交号。各块经同一次 Git 推拉到达。接收方按顺序拼回原始字节，核对完整对象号，把 blob 写到本机供插件使用。空 blob 对应空块列表，停发时同时移除两项。
3. `aigit-multi` 从各机器已接受的现状单按名字收集 `sources`，仅调用本机登记为接收的提供方。空集合也会交接。提供方本身出错时仍调用其余各家，最后汇总失败，下一轮重试。单个来源被拒收时，提供方在 `result.peer_errors` 逐项给出 `machine`、`error` 和 `text`。同步照常收尾，`run --once` 和 `status.last_round` 列出 `peer_errors`，状态页保留警报（长期不在的机器例外，见 [警报](usage.md#警报)），下一轮重试。`error` 为 `format` 时 `aigit-multi` 在说明后加上到那台机器上升级。
4. 提供方读 `git cat-file blob <对象号>`，自行解释格式、选择可信来源、核对适用对象、记录结果、通知本机目录。发送的内容没有本地执行权限。主干变化或接收端配置变化时可以再收到同一批对象。

需要定期从本机采集数据的提供方可登记 `aigit-multi.factRefresh.<名字>`。同步轮在读取待发布的引用之前，按登记的秒数调用 `{"protocol":1,"op":"refresh","machine":"机器号"}`。提供方更新自己的事实引用，并回复同一协议号和操作。同步轮仍处理已有事实和主干，随后报告刷新错误。未登记采集间隔时沿用提供方自行写引用的方式。

例子见 [共享测试](facts.md) 和 `aigit-pro/aigit-multi/tests/facts.rs`。单个名字使用一个 blob，内容格式和升级由提供方负责。旧数据或协议不受支持时应明确报错。

## 版本

版本要用 Git 提交的树和父提交，且有关闭、基线等待和保留期，故直接使用版本引用。`offer` 的请求另带 `shared`（共有主干或 null）、`keep_days`、`now`（Unix 秒），返回 `result.changes`、`result.landed` 和可选的 `result.pins`，字段见 [现状单](remote.md)。

`aigit-multi` 按来源合批取回缺少的版本提交，向版本提供方发 `receive`。此时 `remote` 是主远端名，`sources` 是所有已接受的机器号到现状单提交号的映射，`targets` 为本轮要处理的 `[机器号, 现状单提交号]` 数组。版本提供方只操作本机的对象、中心和暂存引用。

```json
{
  "ok": true, "protocol": 1, "op": "receive",
  "result": {
    "applied_updates": [["机器号", {"oid":"现状单提交号","main":"本机主干","complete":true}]],
    "published": [["改动号","版本提交号"]],
    "closed": ["改动号"], "waiting": 0, "peer_errors": []
  }
}
```

`complete: false` 表示等待基线或主干推进，记录为 null 表示下轮重试。`peer_errors` 每项含 `machine`、`text`、`since`。接收和关闭的规则见 [版本](versions.md)。

## 共有主干检查

```json
{"protocol":1,"op":"check","machine":"本机号","remote":"origin","branch":"main","candidate":"aigit-check/本机号","commit":"待推完整提交号","published":true}
```

```json
{"ok":true,"protocol":1,"op":"check","result":{"commit":"待推完整提交号","decision":"pending","detail":"等待检查"}}
```

- `published: false` 时仅接受 `publish`。`aigit-multi` 按远端原值带条件地推到该机的候选分支。
- `published: true` 时接受 `pending`、`failed` 或 `passed`。答复必须对应同一个 `commit`。等待和失败仅拦主干，版本和现状单继续同步。
- 候选合并的父提交和树一致时沿用已有提交号。别人先推进了主干，下一轮按新父提交重算、重新检查。
- 这里的检查对象是要进入共有主干的实际提交。内核落地前临时构造的候选由本机检查。自建远端的接收钩子另有 [服务端接口](server.md)。

## 本机主干推进前

拉到对象后，按登记逐个运行 `aigit-<名字> before-advance --json`。调用时机是本机快进、采用已推成的分叉合并提交或自动让路入队之前。让路入队时，`to` 是触发让路的共有主干。标准输入传一个 JSON 对象。

```json
{"version":1,"from":"本轮看到的本机主干完整提交号","to":"本轮准备接入的共有主干完整提交号"}
```

程序完成本机处理后退出 0，标准输出写 `{"ok":true}`。每家限时 10 秒。同步轮可能再次交接同一段提交历史，处理应当可重跑。未确认的轮次里，版本与现状单照常同步。

- 登记 `v1` 时，头两轮未确认先等下一轮。连续三轮未确认后允许推进，并在 `aigit multi status` 报 `before_advance` 警报。
- 登记 `v1:required` 时，收到确认才推进本机主干或将让路退回入队。连续三轮未确认时也报 `before_advance` 警报，说明本机主干仍在等确认。

两种登记使用相同的输入和回答。后续确认成功清除警报。普通登记撤掉后也清除警报。

提交可以指定接收机器必须完成的操作。每次准备推进时，按先祖在前的顺序读取 `from..to` 中的提交尾注，包括分叉合并带来的提交。

- `Aigit-Before-Advance: <插件名> <机器号> <操作编号>` 要求该机器收到对应插件确认后再推进。缺少登记时立即提示恢复登记，本机主干等候。
- `Aigit-Before-Advance-Done: <插件名> <操作编号>` 解除本批历史中对应的要求。某插件仍有其他未结操作时，仍需确认。

多个操作共用一次回调。登记和程序都由本机提供。
