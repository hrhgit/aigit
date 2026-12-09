# aigit-plus：内核外面的插件

内核只做四件事（见 `docs/core/README.md`）。让多个 agent 真正自动地协作起来，还要有人把 agent 的改动记成版本、把撞上的事告诉它、替它请求落地、落地之后检查主干。这些都做成插件，放在这一层。

**这一层不另起 AI。** 只把话交给已经在跑的 agent；要另派一个 AI 去做的事（比如替作者解冲突）不在这里。

**一个安装包，几个插件。** aigit-plus 是安装包的名字，一次把下面的插件都装上。用的时候没有 `aigit plus` 这条命令：每个插件是自己的程序 `aigit-<名字>`，有自己的命令（`aigit <名字> …`）、自己的 `install` 和 `uninstall`，互不依赖，单装、单拿掉都行。它们和 aigit 的来往只用 `docs/plugins/README.md` 里的接口，不改内核。几个插件都要的找仓库、读 git 配置、调 aigit、经 `aigit plugin add|remove` 登记 `aigit.onEvent`、命令行公共选项和出错格式放在库 `aigit-plugin-kit` 里，免得每个插件各写一遍；它只是编进每个插件的代码，不是单独的程序，插件照样各自运行、互不依赖。

插件的名字、配置项的名字都是暂定的。

## 一圈怎么转

记 → 知 → 交 → 落 → 验 → 回：

| 步 | 做什么 | 谁做 |
|---|---|---|
| 记 | agent 改完文件，记一个版本（`publish --path`） | `aigit-agent` |
| 知 | 版本和主干、和别的改动撞上了，告诉正在做这个改动的 agent | `aigit-agent` |
| 交 | 到了落地时机，请求落地（`land`） | `aigit-agent` |
| 落 | 排队，候选进主干 | 内核 |
| 验 | 落地之后在主干上跑测试，坏了找出是哪次落地 | `aigit-test` |
| 回 | 冲突、没落成、弄坏了主干，这些话交回给那个 agent，它接着改 | `aigit-agent` |

处理不了的事变成警报挂着，不停在等谁的地方。多机同步也是插件 `aigit-upstream`，见 `upstream/README.md`（第一版已做）。一键初始化中心、按角色安装各插件并接入 agent 宿主 hook 由 `aigit-setup`（`aigit setup`）完成，见 `setup.md`。

**警报。** 每个插件自己记警报：出现时记下，解决了自己撤掉，并在各自的 `status --json` 顶层统一给出 `alarms`（每项至少有 `kind`、`text`、`since`）和 `held`（还没交给 agent 的话，没有这个概念的插件给空数组）。`aigit status` 并行调用登记在 `aigit.preLand`、`aigit.onEvent` 里的每个插件的 `status --json`（单个时限 `aigit.pluginStatusTimeout`，默认 2 秒）：`--json` 汇总在 `plugins` 里，给人看的输出末尾在“警报：”下直接列出每个插件最多 3 条警报的首行，多的报剩余条数（没有警报就不多说），插件找不到、超时或输出不是 JSON 时显式报错不静默跳过。落地后测试的结果另外写成主干提交上的 git notes，`aigit status` 的 `main_note` 里看得到。

## 不做的

| 项 | 为什么 |
|---|---|
| 审批插件、保护文件 | 不做。落地的规则在 git 配置里，落地改不到；负责人定的东西被改了，事后能看到、能修 |
| 落地前跑测试、版本一出来就先测 | 不做。先落地再测，测试量放在落地后这一侧减 |
| 自动撤回 | 不做。主干坏了往前修，修不好报警 |
| 另派 AI 去解冲突（旁路适配） | 不在这一层，这一层不另起 AI |
| 自动拆文件 | 不做。拆要懂代码，这一层不另起 AI；拆本身又最容易和别人撞上。`aigit-bigfile` 只挑时机、出拆分任务，见 `bigfile.md` |
| 先行档（大改动先落，和它冲突的别人等着） | 先不做。新版落地勤、落地前不跑测试、冲突在记版本时就知道，旧版要它的原因基本没了；旧版也从没打开过。先看 `aigit agent status` 里的次数，真有改动被拖住再做：落地前回答“还要等”，先行的改动落地或过期时 `queue retry`，不用改内核 |

## 先后

1. `aigit-agent`：四家一起设计，先做 Claude Code。
2. `aigit-test` 最简的一版（已完成）。
3. 用真的 agent 跑几圈（已完成，量出来的数见 `../ideas.md`）。
4. 按跑出来的情况加厚：提前发现不碰同一个文件的冲突（`aigit-crosscheck`）、合并驱动（`aigit-mergedriver`，解掉两边在同一处各插几行的假冲突，见 `mergedriver.md`）、热点文件榜（见 `bigfile.md`）、用依赖图给测试自动分块（依赖图做成几个插件共用的一层，见 `graph.md`）。
5. 多机同步：`aigit-upstream`，见 `upstream/README.md`（第一版已做）。
6. 网页总览：`aigit-web`，多机同步的前端，原来的“给人看的总览”一起做进去，设计见 `web.md`（第一版只看不动手，已完成）。
7. 给以后派活留的接口：`aigit agent status` 加读过、改过的路径（已完成，见 `agent/README.md` 的“读过什么”；派活和编排程序不做，见 `../ideas.md` 的“记下读过什么”）。

以后的构想（先测后落、唤醒闲着的会话等）和跑出来的数，见 `../ideas.md`。

**眼下的顺序**（第 4 步，照三圈量出来的数）：

1. `aigit-crosscheck` 的提示默认打开（已完成）。
2. 合并驱动 `aigit-mergedriver`（已完成，见 `mergedriver.md`）。
3. 话只对某一版成立：插件交的话可以写明是看哪一版得出的；目录里已经有了更新的版本、插件还没重新确认，就先不说，免得在刚把问题修好的那次改动上还提醒（已完成，`agent tell --version`，见 `agent/premise.md`）。
4. 再跑几圈，专门造出改名先落地的顺序，看第一轮做完还没办完的事怎么交回去（已完成，量出来的数见 `../ideas.md`）。
5. 对主干说的话也只对某一版成立：`aigit-test` 怪到某次落地的话，主干又有了新的落地、它还没测完时先不说，免得修复已经落地还在回合结束时交出旧的“请修”。和第 3 条同一个接口，看的是主干的版本（已完成，`agent tell --main` 和 `--checking`，见 `agent/premise.md`）。
