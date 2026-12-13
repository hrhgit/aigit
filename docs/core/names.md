# 名字：主人、机器、agent

每个版本记三段名字，回答“这是谁、在哪台机器上、用哪个 agent 改出来的”。几个人、几台机器共用一个主干时，冲突提示、`show`、主干历史里都要一眼看出对面是谁。内核只记、只展示，不验身份（验身份放在传输那一层，现在不做，见 `not-doing.md`）。

## 三段

| 段 | 从哪来 | 没有时 |
|---|---|---|
| 主人 | 版本提交的作者，取法和现在一样（见 `storage.md` 的配置） | 一直有 |
| 机器 | 名字默认是主机名，配置 `aigit.machineName` 可以改；另有一个随机号，就是本机中心第一次用时起的那个（`publish` 的 `dir.machine` 用的也是它） | 取不到主机名时，名字用随机号的前 8 位 |
| agent | 记版本时的环境变量 `AIGIT_AGENT`，写成 `<家>/<会话号>`，比如 `claude/5f3a…` | 空：人自己改的，或者没装接 agent 的插件 |

- **机器用随机号认，名字只给人看。** 主机名会重名，也会改。
- **agent 名由记版本的那一方给，不是 agent 自己报的。** `aigit-agent` 从宿主交给 hook 的数据里读出是哪一家、哪个会话，记版本时设上 `AIGIT_AGENT`。这和 git 用 `GIT_AUTHOR_NAME` 指定作者是同一个办法，别的工具记版本时也可以设。
- **只记到“哪一家 + 会话号”。** 子 agent 和主 agent 用同一个工作目录，分开记意义不大；模型以后要记，再加一段。
- **名字按版本记。** 一个改动可以换了会话接着做，几个版本出自不同的 agent；说到改动时用它最新一版的名字。同树同基线去重时也会核对 `AIGIT_AGENT`：这次带了 agent、而已有版本没有或属于另一个 agent 时记一个新版本；都没带、相同或这次没带时照旧去重（不把已有版本上的 agent 冲掉）。

自动观察工作目录用 `publish --agent-on-change`。内容和基线都没变时保留原版本和原作者，换宿主或会话不会把已取消、已拒绝的版本重新送进队列。文件或基线变化、明确给标题或标签时，新版本照常记本次身份。检查身份写法、取样和并发重试都沿用 `publish` 的规则。

## 存在哪

写进版本提交说明的最后一段，和 `Aigit-Change` 放在一起（见 `storage.md`）：

```
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: claude/5f3a…
```

`Aigit-Machine` 先写随机号，空格后面整段是名字（名字里可以有空格）。没有 agent 时不写 `Aigit-Agent`。

落地提交照抄它落的那一版的这两行，所以主干历史里每次落地是谁、在哪台机器、用哪个 agent 做的都看得到。撤回与退回提交写发起方的：`{"protocol":2,"op":"enqueue","revert":...}`（及 `"to":...`）可以带可选的 `who` 对象（`machine` 和 `machine_id` 要同时提供或同时省略，否则报 `bad_name`），不写时用本机中心的身份。

名字跟着提交走：以后多机服务把版本推到别的机器时，名字都在提交说明里，不用另传（早先的 `aigit-upstream` 现已停用搁置，见 `../plus/upstream/README.md`）。

**写法不对就拒绝。** `AIGIT_AGENT` 里有换行、没有 `/`、`/` 前面的家是空的或不是一个普通的词，`aigit.machineName` 里有换行：记版本的命令报错（错误码 `bad_name`），这一版不记。不猜、不改写。

早先的版本没有这两行，机器和 agent 是 `null`，不用为它们写兼容代码。

## 在哪里看到

JSON 里加一个对象 `who`（只加不改，原来的 `name` 照旧）：

```json
"who": {"name": "alice", "email": "alice@example.com", "machine": "laptop", "machine_id": "7f3c9a…", "agent": "claude/5f3a…"}
```

出现在 `show`、`ls`、`op:"changes"` 的改动里，`status` 里撞上的改动里，事件里凡是带改动号的地方，给检查程序的候选输入里，落地记录里。没有的段是 `null`。另外，`{"protocol":2,"op":"main"}` 和 `aigit status --json` 的顶层字段 `machine` 随时给出本机中心的持久随机机器号（首次查询前也已可用），插件不必再从某条改动的 `show.dir.machine` 猜测。

给人看的写成 `alice@laptop/claude#5f3a`（会话号取前 4 位），没有 agent 时是 `alice@laptop`。冲突提示写成“和 alice@laptop/claude#5f3a 的改动冲突”。

## 标签

标签照旧是自由的 `键=值`，内核不解释。原来建议把 agent 软件名、会话号放在标签里；现在有了 `Aigit-Agent`，不再这样放。

## 文档用词统一

文档里一个东西只用一个叫法（JSON 字段名、命令名、配置名是接口，不改）：

| 东西 | 统一叫法 | 不再这么叫 |
|---|---|---|
| `refs/aigit/main` | 主干 | 主干分支、主干镜像 |
| `refs/heads/<aigit.main>` | `main` 分支 | 主干分支 |
| 队列里的一条记录（JSON 里的 `entry`） | 条目；没结束的叫“排着的条目” | 请求（“请求”只指发给内核的 JSON 请求）、想落、正在问、正在落 |
| 落地前被问的程序（`hooks/pre-land` 和登记成 `aigit.preLand` 的插件） | 检查程序 | hook、钩子（这两个词只指 git 的钩子和 `hooks/` 目录下的文件本身） |
| 检查程序对一个候选或版本说的话（存在 `verdicts` 里） | 结论：`pass` / `fail` / `pending` 加 `message` | — |
| 检查程序的标准输出（`pre-land` 协议） | 回答：`allow` / `deny` / `pending` 加 `reason`（由排队的后台程序映射成结论：`allow`→`pass`、`deny`→`fail`、`pending`→`pending`，`reason`→`message`） | — |
| 检查不过或合不进去，条目结束成 `rejected` | 被拒 | 退回 |
| `aigit revert` 撤掉一次落地 | 撤回 | 回退 |
| `aigit revert --to` 回到某个提交的内容 | 退回到某个提交 | 回退、回滚 |
| `main` 分支被 `git reset` 之类弄到后面去 | 分支被退回或改写 | — |
| `aigit queue run` | 排队的后台程序 | runner、队列处理程序、处理程序、后台程序（单说） |
| `aigit plugin run` | 投递事件的后台程序 | 后台程序（单说） |
| 接在中心上的一个目录 | 工作目录（JSON 里是 `dir`） | 来源目录、origin、`origins` 表 |
| 把工作目录登记进中心 | 接入（`enlist` / `is_enlisted`） | — |
| 单个目录把主干并进来 | 跟上主干（`catch_up`；JSON `caught_up_from`/`catch_up_error`） | — |
| 对所有空闲目录做一遍跟上主干 | 铺主干（`spread`；`queue run` 的 `brought`） | — |
| 自动跟上主干总开关 | 自动跟上主干（`aigit.follow`；外部程序仍叫 `aigit.followCommand`） | — |
| 让铺主干暂时跳过一个目录 | 目录占位（`aigit hold`） | — |

## JSON 字段对照

对外 JSON 字段保持只加不改；同一字段在不同命令或请求里意思不同时，按下表区分：

| 字段 | 出现位置 | 意思 |
|---|---|---|
| `main` | `aigit init --json` | `aigit.main` 分支短名（如 `"main"`） |
| `main` | `op:"main"`、`op:"changes"`、`status`、`show`、`land`/`revert` | 主干引用 `refs/aigit/main` 的提交号（完整 SHA） |
| `machine` | `who.machine` | 给人看的机器名（`aigit.machineName` 或主机名；UUID 在 `who.machine_id`） |
| `machine` | 顶层 `op:"main"`、`status`、`dir.machine` | 本机中心的持久随机机器号（UUID） |
| `dir` | `aigit init --json` | 中心数据目录路径（`<git-common-dir>/aigit`） |
| `dir` | `aigit dirs --json`、`op:"connect"`、`mirror.dir` | 工作目录的绝对路径串 |
| `dir` | `op:"publish"`、`op:"changes"`（`with:["dir"]`）、`show` | 工作目录对象 `{"machine","path","git_dir","id","attached","gone"}`（空键省略，`gone` 由命令行补） |
| `branch` | `op:"main"`、`mirror.branch`、`aigit dirs --json` | 分支短名（如 `"main"`、`"aigit/w1"`） |
| `branch` | `aigit status --json` 顶层 | 完整引用名（`refs/heads/…`）或分离头指针时为 `null` |
| `gone` | `op:"changes"` / `show` 的 `dir.gone` | 工作目录是否已不存在、被重建或非本机（本机 `true`/`false`，远端 `null`） |
| `who` / `with_who` | 改动、版本、落地、冲突列表项用 `who`；`conflict_found`/`conflict_cleared` 事件里己方用 `who`、对方用 `with_who` | 三段名字对象 `{"name","email","machine","machine_id","agent"}` |
| `held` | `aigit status --json` 的 `plugins[*].held` | 插件尚未交出的提醒条目列表（与 `aigit hold` 目录占位不同） |
| `pending` | `sync`/`status` | 冲突文件列表（与检查结论 `Decision::Pending` / 条目状态 `waiting` 不同） |

## 要测的情况

验收 148–151（`acceptance/requests-and-plugins.md`）。
