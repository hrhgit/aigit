# 上手、命令、配置、状态和警报

这一篇记 `aigit-multi`（插件名 `multi`，代码在 `aigit-pro/aigit-multi/`）第一轮已做的命令、配置、状态和警报；还没做的项在表里标明“还没做”。

## 上手：每件事一条命令

| 要做的事 | 命令 | 状态 |
|---|---|---|
| 把一个已经在用 aigit 的仓库接上远端 | `aigit multi install <远端>` | 已做 |
| 只共用主干，在做的内容不上远端 | `aigit multi install <远端> --main-only`（`plugins.md`） | 已做 |
| 退出 | `aigit multi uninstall` | 已做 |
| 放远端的地方 | 没有命令：GitHub 上建一个私有仓库，或者服务器上 `git init --bare`。上面不装 aigit | — |
| 一台新机器加入 | `aigit setup --remote <地址>`：空目录里先克隆，再做 `aigit setup` 平常做的事，最后接上远端 | 还没做 |
| 一台常开的机器 | `install --service` 把同步程序装成系统服务 | 还没做 |
| 给自己的服务器加通知 | 在服务器上装通知程序（“服务器上的小件”，`plugins.md`） | 还没做 |

`aigit setup` 原来的 `--role client`、`--role server` 不回来：没有角色了，每台机器都一样（`../plus/setup.md`）。

`aigit multi install <远端>` 里的 `<远端>` 是 git 远端名；传入地址或路径且本机没有该远端时，报 `usage` 并提示先 `git remote add`，不替人添加。安装按六步执行，哪一步不成就停在哪一步，说清卡在哪、怎么办，不悄悄降级；重跑从没做完处接着做；`--dry-run` 不写任何引用或配置，只说要做什么：

1. 核对本机：这里是一个 aigit 中心，git 版本 >= 2.43，插件程序 `aigit-multi` 找得到。
2. 核对远端：远端名存在且连得上。连不上报 `offline`，无权限报 `auth`。
3. 核对历史。远端没有 `main`：把本机主干推上去。远端有且和本机有共同提交：往下走（本机在前时第一轮推上去；落后或分叉在这一版照实报告、主干暂不动）。没有共同提交：停，报 `unrelated`。
4. 试着写自己的现状单。远端拒收 `refs/aigit/…`：停，报 `refs_refused`。带 `--main-only` 时跳过这一步。
5. 记配置：`aigit-multi.remote`（`--main-only` 额外写 `aigit-multi.versions = false`）；远端地址是 `github.com` 时把 `aigit-multi.pushInterval` 记成 `30` 并说明原因（`remote.md`）。
6. 登记插件到 `aigit.onEvent`（事件：`opened`、`version`、`closed`、`landed`、`reverted`、`main_advanced`）和 `aigit.status`，走第一轮并报告：远端有几台机器、拿到几个改动、本机推了什么。

`install` 开始前明说两件事，`--dry-run` 里也写：这个仓库里每个工作目录正在做的内容（包括没提交的）会推到这个远端；现状单里有本机主机名和仓库路径。带 `--main-only` 时这两样都不上远端，不用说。

## 命令

| 命令 | 做什么 | 状态 |
|---|---|---|
| `aigit multi install <远端> [--dry-run] [--moved] [--main-only]` | 接上远端并写 `aigit-multi.remote`，登记 `aigit.onEvent` 和 `aigit.status`（`--service` 还没做） | 已做 |
| `aigit multi uninstall [--json]` | 把远端上自己的现状单换成“已注销”、删掉远端版本引用，清掉 `aigit-multi.remote` 等本机配置并撤掉 `aigit.onEvent`、`aigit.status` 登记；本机中心、主干、改动都不动 | 已做 |
| `aigit multi run [--once]` | 同步程序。`--once` 走一轮就退出；已有另一个同步程序拿着锁时退出 0 并说明 | 已做 |
| `aigit multi status [--json]` | 全的状态（只读，不碰远端，不写文件），见下 | 已做 |
| `aigit multi forget <机器>` | 注销一台不再来的机器（`remote.md`）；`<机器>` 可给机器号前缀或名字，对上多台时报错列出候选 | 已做 |
| `aigit-multi wait <仓库>` | 服务器上被 ssh 叫起的通知程序（`server.md`、`plugins.md`） | 还没做 |

## 同步程序什么时候在跑

- **拉起（`on-event`）。** 本机发生订阅事件时，`aigit-multi on-event` 读完标准输入，直接探测 `<数据目录>/multi/lock` 是否有锁；没人拿着就用 `spawn_detached` 拉起一个脱开的 `aigit-multi run`（清干净 `docs/plugins/environment.md` 里的环境变量）并立刻退出 0。它不调 `aigit`、不碰远端，实测起 **0 个 git 进程**。
- **跑着的时候（`run`）。** 拿排他锁，拿不到就退出 0。先走一轮，之后复用一条 `aigit request --stream` 观察本机事件（不靠 `on-event` 传话），本机有新事件立刻走一轮（两次推送之间至少隔 `pushInterval`），没事件时每隔 `pollInterval` 问一次远端；远端推送通知（`wait`）还没做。
- **闲了自己退。** `aigit-multi.idleExit` 这么久本机没有新事件就退出；设成 `0` 则不退。
- **一个仓库只跑一个。** 靠 `<数据目录>/multi/lock`；第二个看到有人在跑直接退出 0。

内核不常驻，这一条不变。同步程序不存别处没有的状态，`<数据目录>/multi/` 下只放 `lock` 和一份给 `status` 看的 `state.json`（上一轮时间、耗时、成败、离线起点），删掉不影响下一轮结果。

## 配置

都存在 git 的配置里，都有默认值；写错的值直接报 `config` 错并指出键与值，不悄悄回退默认值。

| 配置 | 意思 | 默认 | 状态 |
|---|---|---|---|
| `aigit-multi.remote` | 定先后的远端（git 远端名） | `install` 时写 | 已做 |
| `aigit-multi.versions` | 要不要让在做的版本互相看见（`versions.md`）；`false` 时远端只有 `main` | `true`；`--main-only` 写 `false` | 已做 |
| `aigit-multi.pollInterval` | 没有通知时隔几秒问一次远端 | `5` | 已做 |
| `aigit-multi.pushInterval` | 两次推送之间至少隔几秒 | `2`；`github.com` 上 `install` 写 `30` | 已做 |
| `aigit-multi.idleExit` | 本机多少秒无事件自动退出；`0` 是不退 | `600` | 已做 |
| `aigit-multi.keepDays` | 落过地的版本进了共有主干后再留几天；`0` 是一直留 | `14` | 已做 |
| `aigit-multi.staleDays` | 一台机器多少天没来，在状态里标 `stale` | `30` | 已做 |
| `aigit-multi.also` | 只拉的来源，可以写几个 | 没有 | 还没做 |
| `aigit-multi.alarmAfter` | 远端连得上，本机落地多少秒未进共有主干就报 `not_shared` | `600` | 还没做 |

## 状态

`aigit multi status` 不碰远端、不写任何文件，只读本机引用里的抄本、`state.json` 和本机中心现状。未安装时输出 `installed: false`。人类可读输出第一行是一句摘要（例如 `多机：origin，3 台机器，2 秒前同步过；本机有 1 次落地还没进共有主干`；只共用主干时不写几台机器；主干 `behind`/`diverged` 时注明“主干落后/分叉，这一版的同步程序还不会合”）。注：`aigit status` 目前只汇集插件 JSON 里的 `alarms` 和 `held`，不展示非警报摘要行；摘要行已写入 `summary` 字段，等 `aigit status` 补上展示口。

`aigit multi status --json` 字段固定（以后只加不改）：

```json
{"ok": true, "installed": true, "remote": "origin", "versions": true, "running": false,
 "last_round": {"at": 0, "ms": 0, "ok": true, "error": null},
 "offline_since": null,
 "trunk": {"local": "<提交>", "shared": "<提交或 null>", "relation": "same", "unshared_landings": 0},
 "machines": [{"machine": "…", "name": "…", "site": "…", "self": false, "written": 0, "seq": 0,
               "changes": 0, "stale": false, "forgotten": false}],
 "waiting": [{"change": "…", "machine": "…", "commit": "…", "base": "…"}],
 "closed_here": [{"change": "…", "machine": "…"}],
 "alarms": [{"code": "duplicate_machine", "message": "…", "kind": "duplicate_machine", "text": "…", "since": 0}],
 "held": [],
 "summary": "多机：origin，2 台机器，2 秒前同步过"}
```

`trunk.relation` 为 `same`、`ahead`、`behind`、`diverged`、`none` 之一；第一轮仅在 `none`/`ahead` 推主干，`behind`/`diverged` 原样报告且不报警。

## 警报

原则：自己会好的不报警，只在状态里写；要人动手的才报警，每条只给一种办法。每条警报同时带 `code`/`message` 与 `kind`/`text`（供 `aigit status` 读取）以及 `since`。

| 警报 | 什么时候 | 办法 | 状态 |
|---|---|---|---|
| `auth` | 远端拒绝：没权限、钥匙不对 | 修好权限 | 已做 |
| `refs_refused` | 远端不收 `refs/aigit/…` 引用 | 换一个远端，或改用 `--main-only` | 已做 |
| `duplicate_machine` | 另一个地方在用同一个机器号 | 拷出来的删 `.git/aigit/` 重 `aigit init`；搬了位置跑 `aigit multi install --moved` | 已做 |
| `forgotten` | 本机被别人注销了 | 重跑 `aigit multi install <远端>` 接回来 | 已做 |
| `format` | 别的机器的现状单格式比本机认得的新 | 升级本机的 `aigit-multi` | 已做 |
| `merge_rules` | 合并规则的指纹和别的机器不一样 | 把合并驱动和有关的配置装成一样 | 已做 |
| `unrelated` | `install` 时本机主干和共有主干无共同提交（安装出错码） | 人决定留哪一边 | 已做（安装报错） |
| `main_conflict` | 在 `main` 上用 git 做的提交和共有主干冲突 | `git revert` 那个提交（`trunk.md`） | 还没做 |
| `not_shared` | 远端连得上，本机落地过了 `alarmAfter` 未进共有主干 | 看原因往前修、撤回或看检查 | 还没做 |

不报警的：断网（状态里写 `offline_since` 和离线多久）、推送因别人先到被拒、别的机器的改动在等主干（`waiting`）、别的机器超过 `staleDays` 没来（`stale: true`）、本机主干落后/分叉（第一轮暂不会合）。
