# 计划：落地被撤回以后

> 2026-12-10 晚改了做法：原来是“被撤的内容回到原目录，变回没落地的修改”，做了三轮，审出 59 条、53 条，丢内容的走法大半出在“回目录”这条例外上（每条跟主干的路都得记着它、内容归哪个改动、原样的内容怎么不自己溜回主干）。这个仓库自用到现在一次撤回都没有，为少见的事背了最复杂的一块。负责人：“我觉得这个不回目录的设计更好，他自己去看什么被撤回就行”，“它不用专门加一条命令把，直接去读 git 历史行不行？”。下面记录采用的做法。原来的实测在 `multi/revert-findings.md`，原来三轮的复审报告留作材料。

## 一条规矩

**撤回就是主干上的一个提交，哪个目录都照平常跟主干，没有例外。** 被撤的内容从主干上没了，各个目录跟上时也就没了，写它的那个目录也一样。内容不会丢：那次落地的提交一直在 git 历史里，各个工作目录和主干在同一个仓库里，`git show <落地提交>` 就看得到。

## 做法

1. **跟主干不开例外。** 所有把目录带到主干的路（`core/workdir.md` 列的那几条，加上主检出对齐、主检出 `post-commit` 和外部文件系统跟随）按主干顺序经 `FollowSteps`（按 `aigit-dir-id` 从内核查落地记录，不靠 `aigit-work.json`；跳过不以当前基线为祖先的第一父提交，不把 `HEAD` 换成不含当前基线的提交）先并入本目录错过的每次落地，最后并入当前主干。每一步都做三方合并，走完才推进基线。目录里还有基于那份内容的没落地修改的，照平常的主干冲突走。
2. **改动的开关。** 内核的规则不动：因为落地关掉的改动，落地被撤、没有生效的落地了，就重新打开。工作目录这边只有一条：重新打开的改动，目录还挂着它就照旧（agent 接着改就是发新版）；目录仍挂着它却已删除时关成 `gone`。目录没挂着它（目录空着或在做别的），命令行把它关掉，有生效落地时关闭原因 `landed`，否则 `reverted`。关闭请求带 `expect.queued: false`。内核回 `changed` 且 `data.queued` 为 `true` 时保留排队的改动。重排成功后按 `landed` 收尾，取消后仍按 `reverted` 关闭。
3. **`aigit status` 不说已经被撤的落地“已落地”。** 照旧。
4. **aigit-agent 说一次。** 撤回附注是“看看就行”的话：活动会话中挂为一次性文件提醒（`todo: true, once: true`，挂在被撤的文件上，不经 `last_files` 在无关工具调用插话），改到被撤文件就说，后台任务挂着时（含宿主省略后台字段但本地有已确认后台占位）等回合结束再交，剩下的在提交或回合边界交付，空闲时叫醒；会话结束后才到的挂为普通文件附注（`todo: false, once: true`），留到下个会话碰到相关文件时说。无论何时到达，撤回附注都不建 `session_ended`/`waiting` 警报、不出 `aigit-web` 决策卡片，`aigit agent tell --key <键> --clear` 可以清掉。话只给一种做法：

   > 你落地的“<标题>”被撤回了：<撤回提交的说明>。改到的文件：<文件>。原来的内容在提交 <落地提交>，用 `git show <落地提交>` 看；要的话自己从里面拿回来再改。

   `-m` 给出的原因标为转述。程序生成的默认说明省略，包括 `--to` 的默认说明。

5. **撤不动时说出压在上面的是谁。** 照旧：`aigit revert` 因为后来的落地改过同一个文件被拒时，列出那几次落地和普通提交，其中的落地提示用 `aigit revert` 撤回，普通提交只列号和标题。

## 实现

工作目录、主检出（含 `post-commit`）和外部跟随共用 `FollowSteps`（仅在确有未跟过的本目录落地时才查 `rev-list`）。`workdir/dirs.rs` 的 `close_gone` 在命令起止、`queue run` 每条后、`mirror::intake` 及 `main-hook` 统一清理（含同一 `dir_id` 下多余的旧开改动按 `replaced` 关闭）；主检出 `post-commit` 与 `mirror::intake` 推进主干到清洁主检出后走同一个 `reached_main`。所有工作树写盘经 `workdir/write/recover_files.rs` 的 `WriteStep` 记录，动引用前记下确切目标 `ref_to`，中断后先校验记录格式，只有当前格式才交给 `workdir/write/step_verdict.rs` 按证据分四种办（已实现，详见 `core/workdir.md`“并入主干”）：引用已在目标或从它按第一父接着提交的只做可重复收尾；确实没开始动引用的按文件与暂存区回退；引用回到原处且文件、暂存区确已回到写前的只删记录；其余保留现场，只给“放回原分支的确切提交再 sync”或 `aigit sync --recover`（预演、确认码、备份后归档，命令行选项，不加内核请求）一个出路。`aigit status` 不恢复中断的写盘、不收尾 `merging`/`following`、不改名坏掉的状态文件，只读地给出诊断（`unfinished_write_detail`）。无法识别的写盘记录原样保留，恢复命令报 `unfinished_write`。

`workdir/reverted_status.rs` 生成 JSON 字段 `reverted`（含 `reason`、`reason_body`、`default_reason`）、`reverted_total` 和 `reverted_skipped`，按**撤回提交**在主干上的先后排（最新的撤回在前；同一撤回提交撤多笔时再按落地先后，新的在前），默认列 20 次，`aigit status` 文本也列出（按 git 规矩解析撤回说明、去掉 `Aigit-` 尾注行、在标题外印出最多 4 行正文，并在每条后固定给出 `git show <落地提交>` 指引，兼容单段与多段两种说明格式；`aigit show` 里 `[已撤回]` 的版本同样带上落地与撤回提交号），`aigit status --all-reverted` 列全部；解析 `Aigit-Rollback:` 尾注去空白，目标提交找不到时跳过该条并在文字里提示一句，不让 `status` 整体失败。插件首次读取时记下当前撤回提交与 `reverted_total`，之后只通知新增的撤回，按撤回提交去重，每批溢出用独立键（`reverted-overflow:<旧>:<新>`），指引 `aigit status --all-reverted`。取回的内容走普通自动落地时机。

## 不做的

- 不加“把被撤的内容取回来”的命令：读 git 历史就行。
- 不自动再落被撤的内容，也不替 agent 判断它该不该再落。

## 对多机

抢输以后被退的内容和单机上人做的撤回走同一条路，不额外做自动再落（`multi/trunk.md` 的“被退的内容怎么回去”）：抢输产生的退回提交带 `Aigit-Multi-Yield: <本机机器号>` 与让路说明，各个目录照平常跟主干，`aigit-agent` 照平常对原目录说一次撤回并转述说明，agent 自己 `git show <落地提交>` 拿回来再改。以后若要加自动再落，在同步程序合上共有主干之后，从带 `Aigit-Multi-Yield: <本机机器号>` 的退回提交上的 `Aigit-Revert` 找回被退版本重新请求落地。

## 场景测试

`crates/aigit/tests/revert_back/`、`revert_follow.rs`、`revert_recovery.rs`、`reverted_history.rs`、`write_step_recovery.rs`、`workdir_w04_w26.rs`、`merge_at_theirs.rs`、`recover_rollback.rs`、`workdir_carried_and_close.rs`、`wdrest_fixes.rs`、`wdrest_resolution.rs` 用真实命令覆盖 `multi/revert-findings.md` 的第 1–7、9 种情形与多步跟随、单路回退恢复、状态清查及复审回归。第 8 种在 `aigit-plus/aigit-agent/tests/landing_reverted.rs`，同时测试空闲叫醒及批量撤回。`reverted_hosts.rs` 与 `agent_w16_w21.rs` 核对各宿主送话时机与边界行为。`catch_up_tail.rs` 核对目录还挂着原改动时能接着改。

## 状态读取开销

第二轮的测量使用格式 3，三个目录合计 3000 个改动、1000 笔已撤落地。`bench_status.py` 实测默认模式 `status --json` 447 ms，`publish --path` 449 ms，`dirs --status` 1163 ms。纯 Git 进程分别为 575、586、1630 ms。一次退回 300 笔后，纯 Git 读取一个目录的 `status` 用 234 ms，启动 82 个 Git 进程，只对 20 笔算文件差异。
