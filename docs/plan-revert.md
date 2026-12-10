# 计划：落地被撤回以后

> 2026-12-10 下午：对照只读审查（`/home/user/wt/revbackrev-out/report.md`，59 条）完成结构重做（`revfix`）：被撤落地只问内核、命令行把结构化状态完整交出、所有把目录带到主干的路径共用一处换基础、换基础冲突照普通主干冲突走、旧改动先发新版再关、“原样内容不自动再落”每次现算并删掉 `revert_hold`/`landing.reverted`/`all_told`/`catch_up_error_keep`/`wait_for_spread`。下面各条“实际实现”已按重做后的代码更新。第 2 条里“`aigit status` 严格只读”不对：它平时也会带着目录跟主干。 这一轮还没复审过，复审（`revfixrev`）在跑；留下两处要内核补的：关改动时带“现在没有生效的落地”这个条件，同一步里到了又被撤的落地查不到。

2026-12-10 写并实现完成。实测的现状在 `multi/revert-findings.md`：内容不丢，但 agent 不知道，重新打开的改动没人管，几处说法互相矛盾。多机的抢输靠这条路（`multi/trunk.md`），所以排在多机第 0 步里。下面“做法”的六条均已按方案落进 `crates/aigit` 和 `aigit-plus/aigit-agent`，内核库 `crates/aigit-core` 未改，各条末尾注明实际实现与细微差别。

## 一条规矩

**被撤回的落地回到它的目录，变回那个目录里没落地的修改。**

对目录来说，“落地被撤回”和“落地被拒”是同一件事：交上去的那一版没能留在主干上，内容还在自己手里，改好再落。现在两者差得远：被拒时改动还开着、内容在目录里、aigit-agent 会说；被撤回时内容被从目录里拿掉、改动没人管、没人说。把被撤回并到被拒上，后面的事（告诉 agent、和主干冲突怎么办、再落一次）就都是现成的。

## 做法

### 1. 目录跟主干，越过“撤回自己落地”的提交时，不拿掉那份内容

目录跟主干是一次三方合并，基础是目录现在的基线。改成：从基线到新主干的这一段第一父提交线上，有撤回提交撤的是**这个目录自己的落地**（看改动记着的目录号）时，基础换成“基线去掉那次落地的内容”。

这样合并下来：别人的改动照常进来，那次落地的内容留在文件里，算这个目录自己的修改。空闲的目录只越过一个撤回提交时，文件一个字不变，只挪基线。

这和落地时已有的那条是一对（`core/merge.md`）：改动有一版已经落了、新一版的基线还不包含它，合并的基础是“基线加上已落的那一版”。

所有把目录带到主干的路径（`core/workdir.md` 列的那几条）用同一处判断，不各写一套。

> **实际实现**：集中在 `crates/aigit/src/workdir/reverted.rs`（`own_reverts`、`has_crossed`、`start_base_tree`、`adjust_base_for_reverts`、`merge_with_reverts`）。查本目录被撤回的落地只问内核 `op:"changes" {with: ["dir", "landings"]}`（`reverted` 非空且同版本当前无生效落地），不再扫 git 第一父提交线；“目录越过撤回”统一由 `has_crossed`（撤回提交是目录基线的祖先）判定；`start_base_tree` 就地按内核 `effective_base` 口径算出初始基础树，不再构造假 `op:"merge"` 请求。`sync`、`catch_up`/`spread`、合并定稿（`finalize.rs`）、主检出 `post-commit` 重放（`mainhook/post_commit.rs`）、主检出快进（`mirror/align.rs`，缺或坏 `aigit-work.json` 时凭 `aigit-dir-id` 同样识别）与 `aigit.followCommand`（`follow.rs`，仅越过自己撤回时不交给外部命令，非 0 退出照实报错）全部共用这一处换基础。换基础遇冲突不再退回原基线、不抹内容、不写常驻 `catch_up_error`，直接按普通主干冲突处理，`aigit merge` 用换过的基础把冲突标记写进文件。

### 2. 改动跟着内容回到目录

越过的那一刻：

- 目录没有别的改动在做：被撤回的改动重新挂回这个目录，和“还没关就被撤回”的改动一样（`aigit status` 现有的那句“改动 X 已撤回，可以接着改或者 `aigit abandon`”）。`core/workdir.md` 里“已经关掉再被撤回重开的改动不自动重绑”这一句跟着改。
- 目录正在做另一个改动：那份内容并进正在做的这个改动里（它就在目录的文件里），被撤回的旧改动关掉。
- 目录已经不在了：旧改动照“目录没了，改动就结束”关掉。

所以不再有开着却不挂在任何目录上的本机改动。实测里那一串毛病（旧改动永远留在 `aigit ls`、对原目录说“另一个工作目录也在改”、重落被拒后 `aigit merge` 说没有改动、重落成了不关）都出在这种改动上，一起没有。

> **实际实现**：集中在 `crates/aigit/src/workdir/reverted_settle.rs`（`settle_crossed_reverts`、`pick_crossed_reverted_for_load`、`close_reverted_on_abandon`）。`WorkDir::load` / `align_binding` 只对齐绑定、绝不顺手关改动（缓存与本地绑定不一致时现查内核复核，缺 `aigit-work.json` 时只读 `status` 仍能找回不挂着的重开改动）。写路径在基线真正越过撤回提交且无未解冲突后才收拢：有在做的改动留它，空闲时按 git 祖先顺序选最新被撤的改动挂回目录（保留 `next_title`）；需要吸收其余被撤旧改动（或已绑定改动最新版的基线含被撤落地）时，先在越过撤回的新基线上发一版把内容记进留下来的改动、写入 `absorbed_reverts`，再现查确认仍无生效落地后带 `expect.queued: false` 关掉其余旧改动；未越过时什么都不关、什么都不挂。`aigit abandon` 同步关闭尚未越过的重开旧改动；`aigit revert` 落地后顺手跑 `close_gone`，原目录已删时立即可关成 `gone`。

### 3. `aigit status` 不再说已经被撤的落地“已落地”

“上一个改动 … 已落地”只在那次落地还算数时显示。

> **实际实现**：`report.rs::format_last_landed` 复用本条命令的开着改动缓存（无撤回时不增发 `op:"changes"`），在 `--json` 中追加 `reverted`/`relanded`；`aigit status --json` 与 `aigit dirs --status --json` 经 `reverted_status.rs` 统一输出结构化 `reverted` 数组（含 `landing`、`revert_commit`、`change`、`version`、`title`、`reason`、`files`、`crossed`、`content`=`unchanged|modified|removed`），`dirs --status` 补齐每目录 `base`；`work_text.rs` 在 `last_landed` 已消费后仍从 `reverted` 提示未越过的撤回，有未解冲突时省略“没有进行中的改动”；`report.rs` 与 `dirs.rs` 直接剥离本目录旧改动的自碰撞（无撤回零额外请求）。

### 4. aigit-agent 说一次，走“被拒”那条路

听到 `reverted`，改动的目录在本机时，照“落地被拒”的同一条路送话：agent 在回合里就在回合的边界说，空闲就叫醒，会话结束了留给下一个会话开头。话是送的时候现算的：

> 你落地的“<标题>”被撤回了：<撤回提交的说明>。内容还在这个目录里，现在是没落地的修改（<文件>）。改好以后照常落地；不要了就把它从文件里去掉。

之后它和主干有冲突，走现成的“主干有新内容，和你改的冲突”。

> **实际实现**：`aigit-agent` 重写 `core/reverted.rs`（纯内存、零 git/aigit 调用），删掉 `landing.reverted`、自算越过/活落地/文件比对与 `events.rs` 的 `wait_for_spread` 轮询；hook 刷新、`on-event`（含 `closed` 事件经单次 `dirs --status`）、`status` 与 `alarms` 直接读命令行给的 `reverted` 列表。`reverted:<落地提交>` 统一归 `MAIN`（独立 `Lead` 子 agent 同样听得到，防同目录 `Helper` 偷听）；`trim_kept_done` 不淘汰仍活跃的已说完 `reverted:*`；同文件只交一件事：`reverted` 压过 `caught-up`（不误拒整文件写入），有主干冲突时先只说冲突解完再说撤回，与同改动或重叠文件的 `land-failed` 只留一句；`aigit abandon` 关改动后由 `on-event(closed)` 撤掉待办与 `session_ended` 警报。

### 5. 原样的内容不自动再落

aigit-agent 每个回合结束都自动落地。目录里的内容和被撤回时一模一样、agent 没改过时，这一次不自动落；改过了，或者 agent 自己提交了，照常落。不然人刚撤回，下一个回合结束它又原样回到主干。

这是落地时机上的一处例外，原因和“最近一次检查失败，这一版先不自动落”一样：已经有人明说这一版不行。

> **实际实现**：删掉持久化标记 `landing.revert_hold` 与“都说过没有”（`all_told`）。自动落地在 `timing.rs` 只有一道门：每次要自动落（回合结束、检查通过、信号 4/5，以及 `git commit` 与合并收尾信号 1）都现看命令行刚给的 `reverted` 列表，只要存在 `crossed == true && content == "unchanged"` 就返回 `Landing::Reverted` 不自动落，并保证待办挂在对应文件上；agent 改过这些内容（`modified`）或拿掉（`removed`）后门就开；未越过撤回提交的目录不拦；显式运行 `aigit land` 不过这道门。四家宿主在回合结束送不出去时（如 `dsh` `turn/end`、`StopFailure`、`Interrupt`、失败 `Stop`）标 `due_next_turn`，于下一轮开头（`TurnStart`/`BeforeModel`）送出。

### 6. 撤不动时说出压在上面的是谁

`aigit revert` 因为后来的落地改过同一处被拒时，报错里列出压在上面的那几次落地（提交号、标题），并给一种办法：先撤它们。命令行自己从主干历史算，不加内核接口。

> **实际实现**：`crates/aigit/src/revert.rs` 在撤回遇 `conflict` 时，用 `git log -z --topo-order -- <paths>` 在主干全部可达历史（不只第一父提交线）里找候选，向内核批量查 `landings` 排除已撤落地并取内核改动标题；非落地的普通 git 提交单列在 `data.blocking_commits` 并在 `detail` 中标为“普通提交”，不叫作落地；文案照实写“后来改过同一个文件的”；`aigit revert --no-wait` 之后的 `aigit queue wait`（`wait.rs`）走同一函数补齐清单与 `detail`。

## 不做的

- 不加“把被撤回的内容取回来”的命令：内容本来就不拿走。
- 不加“把被撤回的那一版原样重新请求落地”的命令：目录里有内容，`aigit land` 照常。同步程序抢输以后的重新请求用的是内核请求，现在就有。
- `aigit revert` 一次撤几个：不做，同步程序一个一个撤。
- 内核里撤回、重新打开改动的规则不动；动的是工作目录这一边（跟主干、挂回目录）和 aigit-agent。

## 对多机

- 抢输被撤回的落地，在它自己的机器上回到原目录；合上共有主干以后它和主干冲突，agent 照平常被告诉。`multi/trunk.md` “抢输以后，改动那一边”写的就成立了。
- 同步程序抢输第 5 步重新请求落地、又落成了的那些（连带撤回、其实并得上的）：目录里的内容和主干一样，改动照平常自动关。
- 别的机器上，这个改动重新打开、不挂目录，归它自己的机器管，照现状单走（`multi/versions.md`），不变。

## 要测的

`multi/revert-findings.md` 的九种情形各一个测试，断言改成上面的样子：agent 被告诉一次；没有开着却不挂目录的本机改动；`aigit status` 不说已撤的落地“已落地”；只照 aigit 说的做（改文件、回合结束）就能再落一次，不用猜；原样的内容不自动再落；改在同一文件别处时被撤的内容不再悄悄消失。

## 定了的：内容留在原目录

负责人 2026-12-10 定的。另一种做法是照现在这样把内容从目录里拿掉，只告诉 agent、给一条取回的命令，没选。选留下的原因：和被拒并成一件事，不用新命令，没有没人管的改动。代价：人撤回了一个不想要的改动，它的内容还留在那个目录里，要 agent 或人去掉；原样的不会自己再落（第 5 条）。
