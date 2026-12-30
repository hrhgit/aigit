# 自建 Git 远端、订阅和直连

一个能快进推送的 Git 远端就可以共用主干。主干的接收检查与传输身份由 `aigit-server` 在裸仓库上执行。常开运行机则是接入同一主干的普通中心，见 [共享测试](facts.md)。

## 部署裸仓库

在服务器上选择一个新路径、空目录或已有的裸仓库。`--main` 默认取 `main`。已有仓库请按实际分支指定，新增的裸仓库会把 `HEAD` 指向该分支。

```sh
aigit server setup /srv/demo.git -n
aigit server setup /srv/demo.git
aigit server setup /srv/demo.git --check /opt/demo/check
aigit server setup /srv/demo.git --remove
```

- 每次 `setup` 都按本次完整参数设置钩子。预演显示目标和变动，重跑相同参数能补齐缺少的文件。注册后的 `hooks/pre-receive` 调用安装目录下的 `aigit-server`，其摘要保存在 `aigit-server.preReceive`。
- 已有 `core.hooksPath`、其它钩子或手改的钩子需要先由管理员核对。`--remove` 只移除托管的接收钩子，保留裸仓库、主干和其它引用。
- 默认检查保护指定的主干，拒绝删分支和非快进推送。限制只作用于这条分支，因为现状单需要带条件替换、旧版本引用需要按期删除。全仓启用 `receive.denyNonFastForwards` 或 `receive.denyDeletes` 会影响这些操作。

## 检查最终提交

`--check` 可以重复，每个可执行程序从标准输入读一份 JSON，在标准输出返回一份 JSON。Git 接收钩子的工作目录和临时对象环境会传给检查程序，它可以直接查看要进入仓库的提交。第一次创建分支时 `before` 全为零。

```json
{"protocol":1,"op":"check","reference":"refs/heads/main","before":"原提交号","commit":"待接收提交号"}
```

```json
{"protocol":1,"commit":"待接收提交号","allow":true}
```

退出 0、协议号与提交号匹配且 `allow: true` 才放行。拒绝可返回 `allow: false` 和 `message`。钩子向 Git 输出 `AIGIT-REJECT` 加结构化错误，拒绝这次推送。客户端在 `multi status` 报告原因，本机已落地的提交仍可继续修正或用 `aigit revert` 撤回。

钩子延长一次推送的等待时间，适合快检查。耗时测试可交给运行机，或使用 [候选检查](protocol.md)。

## 按 SSH 传输身份认人

先在每台客户端运行 `aigit setup`。用 `aigit request` 的 `main` 请求取得 `machine`，向管理员提供这个完整机器号、Git 作者姓名和邮箱。服务器启用身份核对时一并指定所需检查。

```sh
aigit server setup /srv/demo.git --identity --check /opt/demo/check
```

为每个客户端登记独立的 SSH 强制命令，下面是命令本体。机器号和作者来自服务器上的登记。为便于部署，路径写成服务器上实际安装的绝对路径。

```sh
/opt/aigit/bin/aigit-server serve /srv/demo.git \
  --machine 0123456789abcdef0123456789abcdef \
  --name "Demo User" --email demo@example.org
```

`serve` 在绑定的仓库上执行 Git 读、写或 `aigit-multi wait`，为接收端提供 `AIGIT_PUSH_MACHINE`、`AIGIT_PUSH_NAME`、`AIGIT_PUSH_EMAIL`。采用其它传输时也需要由服务端提供这三个值。

- 现状单只允许登记的机器写入，注销使用本机的已注销单。启用身份核对后，别机执行 `forget` 无权代写该单。
- 版本引用使用改动号和提交号，创建、删除和现状单中声明的版本都核对归属。
- 主干按本次新引入的可达历史检查，包含合并带进来的侧边。带 aigit 身份或落地尾注的提交须与推送者的机器号和 Git 作者相符。普通 Git 提交按主干快进和配置的检查处理。
- 客户端已有中心后，用 `aigit setup --remote <地址>` 接入，默认就订阅变化。普通 Git 托管的账号权限与这里的机器级绑定范围不同。

## 订阅变化和 Git 对象

```sh
aigit multi install origin --notify
aigit multi status --json
```

常驻同步程序对主远端与每个启用的只拉来源各维护一条连接。本地目录直接运行等待程序，SSH 地址用 `ssh` 在服务器调用 `aigit-multi wait --connected -- <仓库>`。普通 SSH 登录需能找到 `aigit-multi`，使用上面的 `serve` 时直接在服务端处理等待请求。也可用 `aigit-multi.waitCommand` 指定本地命令，`AIGIT_MULTI_REMOTE` 是本次远端名。命令需要双向转发标准输入和标准输出，协议见[订阅设计](subscription.md)。

手动观察一次变化可运行 `aigit-multi wait /srv/demo.git --once`。先输出 `{"protocol":1,"event":"ready"}`，分支、现状单或事实引用变化后输出 `{"protocol":1,"event":"changed"}`。持续观察时每行一个对象。

连接用的 `--connected` 走协议 3。客户端先报想接收的内容和已有提交。服务器立即补齐差异，随后每 250 毫秒看文件戳，变化时让 Git 核对引用，直接发新旧提交号和增量包。收到客户端回执才发下一批，期间的变化合成一批。事实随现状单分块送达。客户端核对旧值、包、所需提交和事实内容，再按现有规则接收。验收失败就放弃该批，改用普通 Git 拉取。输入管道关闭后等待程序退出。

`status --json` 的 `notification` 显示总体状态。`subscriptions` 按远端名列出 `mode`（`poll` 轮询、`connecting` 连接中、`listening` 已订阅、`unavailable` 已转轮询）、`incompatible_protocol`（不兼容的服务器协议号）、`invalid_batch`（增量核对失败）、`error`（失败原因）和 `receiving_since`（正在收的一批已超过 5 秒时，写它的开始时间）。断线后按 `pollInterval` 轮询。重连先隔一个 `pollInterval`，连不上就逐次加倍，最多隔 5 分钟，听到远端后重新算起。各来源独立恢复。普通 Git 托管可直接使用轮询。

### 升级顺序

1. 先升级提供等待命令的服务器。强制命令入口更新 `aigit-server`，普通 SSH 入口更新 `aigit-multi`，兼用两种入口就都更新。提供直连的机器也先更新其 `aigit-multi`。
2. 再逐台更新工作机的 `aigit-multi` 和配套版本插件，重启原本运行中的多机服务。订阅默认开着，`aigit-multi.notify=false` 关掉。两端协议不同时走普通 Git，客户端遇到旧协议会在状态里提示升级。
3. 在各工作机运行 `aigit multi status`，逐项核对订阅状态和最近一轮结果。

## 局域网直连

```sh
git remote add laptop user@laptop:/work/demo
aigit multi install origin --also laptop --notify
```

`--also` 可以重复，也可以直接用 `git config --add aigit-multi.also <远端名>`。删除一个来源用 `git config --unset-all --fixed-value aigit-multi.also laptop`。每个接收方分别配置自己需要的方向。

- `aigit-multi.remote` 唯一决定主干先后、本机现状单的回执和推送目的地。其它来源只取对象，直接读取对方仓库时取它供直连的 `refs/aigit/machines/<机器号>`。
- 各来源独立订阅或轮询，按每台机器的有效 `seq` 选择最新单子。统一走看见、接受、应用的流程。等待基线的草稿仍需主干先包含基线。
- 当主远端不可达时，本机仍发布供直连的现状单，并收取可达来源的版本和结论。`multi status --json` 的 `sources` 记录每个来源的机器数、选中的机器和错误。外网恢复后照常合主干。
