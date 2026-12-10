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

## 存在哪

写进版本提交说明的最后一段，和 `Aigit-Change` 放在一起（见 `storage.md`）：

```
Aigit-Machine: 7f3c9a… laptop
Aigit-Agent: claude/5f3a…
```

`Aigit-Machine` 先写随机号，空格后面整段是名字（名字里可以有空格）。没有 agent 时不写 `Aigit-Agent`。

落地提交照抄它落的那一版的这两行，所以主干历史里每次落地是谁、在哪台机器、用哪个 agent 做的都看得到。撤回提交写发起撤回的那一方的：`{"op":"revert",...}` 可以带可选的 `who` 对象（远端撤回时由发起方传入；`machine` 和 `machine_id` 要同时提供或同时省略，否则报 `bad_name`），不写时用本机中心的身份。

名字跟着提交走：版本推到服务器、拉到别的机器（见 `../plus/upstream/README.md`），名字都在，不用另传。

**写法不对就拒绝。** `AIGIT_AGENT` 里有换行、没有 `/`、`/` 前面的家是空的或不是一个普通的词，`aigit.machineName` 里有换行：记版本的命令报错（错误码 `bad_name`），这一版不记。不猜、不改写。

早先的版本没有这两行，机器和 agent 是 `null`，不用为它们写兼容代码。

## 在哪里看到

JSON 里加一个对象 `who`（只加不改，原来的 `name` 照旧）：

```json
"who": {"name": "alice", "email": "alice@example.com", "machine": "laptop", "machine_id": "7f3c9a…", "agent": "claude/5f3a…"}
```

出现在 `show`、`ls` 的改动里，`status` 里撞上的改动里，事件里凡是带改动号的地方，给 hook 的候选输入里，落地记录里。没有的段是 `null`。另外，`{"op":"main"}`、`{"op":"status",...}` 和 `aigit status --json` 的顶层字段 `machine` 随时给出本机中心的持久随机机器号（首次查询前也已可用），插件不必再从某条改动的 `show.dir.machine` 猜测。

给人看的写成 `alice@laptop/claude#5f3a`（会话号取前 4 位），没有 agent 时是 `alice@laptop`。冲突提示写成“和 alice@laptop/claude#5f3a 的改动冲突”。

## 标签

标签照旧是自由的 `键=值`，内核不解释。原来建议把 agent 软件名、会话号放在标签里；现在有了 `Aigit-Agent`，不再这样放。

## 词表与 JSON 字段对照

对外 JSON 字段保持只加不改；同一字段在不同命令里意思不同时，按下表区分：

| 字段 | 出现位置 | 意思 |
|---|---|---|
| `main` | `aigit init --json` | `aigit.main` 分支短名（如 `"main"`） |
| `main` | `op:"main"`、`status`、`show`、`latest`、`land`/`revert` | 主干引用 `refs/aigit/main` 的提交号（完整 SHA） |
| `machine` | `who.machine` | 给人看的机器名（`aigit.machineName` 或主机名；UUID 在 `who.machine_id`） |
| `machine` | 顶层 `op:"main"`、`status`、`dir.machine` | 本机中心的持久随机机器号（UUID） |
| `dir` | `aigit init --json` | 中心数据目录路径（`<git-common-dir>/aigit`） |
| `dir` | `aigit dirs --json`、`mirror.dir` | 工作目录的绝对路径串 |
| `dir` | `publish`、`show`、`latest` | 来源目录对象 `{"machine","path","git_dir","id","gone"}` |
| `branch` | `op:"main"`、`mirror.branch`、`aigit dirs --json` | 分支短名（如 `"main"`、`"aigit/w1"`） |
| `branch` | `aigit status --json` 顶层 | 完整引用名（`refs/heads/…`）或分离头指针时为 `null` |
| `gone` | `show`/`latest` 的 `dir.gone` | 来源目录是否已不存在、被重建或非本机（本机 `true`/`false`，远端 `null`） |
| `who` / `with_who` | 改动、版本、落地、冲突列表项用 `who`；`conflict_found`/`conflict_cleared` 事件里己方用 `who`、对方用 `with_who` | 三段名字对象 `{"name","email","machine","machine_id","agent"}` |
| `held` | `aigit status --json` 的 `plugins[*].held` | 插件尚未交出的提醒条目列表（与内核 `aigit hold` 目录占位、队列 `pre-land` 持单 `ask_cancel_holders` 不同） |

代码和文档里一个概念只用一种叫法（保留的既有 JSON 字段在括号里标明）：

| 概念 | 统一叫法 | 代码 / 配置 | 保留的 JSON 字段 |
|---|---|---|---|
| 把工作目录登记进中心 | 接入 | `enlist` / `is_enlisted` | — |
| 单个目录把主干并进来 | 跟上主干 | `catch_up` | `caught_up_from`、`catch_up_error` |
| 对所有空闲目录做一遍跟上主干 | 铺主干 | `spread` | `queue run` 的 `brought` |
| 自动跟上主干总开关 | 自动跟上主干 | `aigit.follow`（外部程序仍叫 `aigit.followCommand`） | `mirror.follow` |
| 让铺主干暂时跳过一个目录 | 目录占位 | `aigit hold`（`hold.rs`） | — |
| hook 回答“还要等” | 还要等 | `Decision::Pending`（队列条目状态 `waiting`） | `pending`（`sync`/`status` 冲突文件列表） |
| 队列请求类型 | 落地 / 撤回 / 退回 | `queue.kind`（`land` / `revert` / `rollback`） | `kind`（CLI 直接读，不按 `to`/`reverts` 猜） |

## 要测的情况

验收 148–151（`acceptance.md`）。
