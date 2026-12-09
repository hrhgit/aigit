# 什么时候落地、落地结果与冲突

## 落地边界

**只认两个明确的边界。** 每次工具调用后仍照常记版本，但不在回合中途猜“改完了没有”。
旧的信号 4（换地方写）、信号 5（闲步数）和 `idleSteps` 已移除：实测中它们容易在
半成品时提前触发落地；中途是否写完留给 agent 自己判断（见 `../../ideas.md`）。

1. **回合结束（按 `TurnDisposition` 分类）。**
   - `Complete`（宿主确认正常结束且无后台任务）：落当前版本。
   - `Unverified`（宿主没说清是否还有后台，如 Codex 标准 `Stop`、旧版 Claude 缺
     `background_tasks`）：仅当当前版本等于本轮**验证过的版本**（`checked_version`）
     且本地无确认过的后台占位时落。
   - `WaitingBackground` / `Failed`（还有后台任务、出错或被打断）：只记版本，
     不落地、不续行、不标空闲。
2. **agent 做了 git 提交，且工作目录干净。**
   - 每次放行的 hook 直接读 `.git` 记下该 agent 上次看到的 HEAD（不起 git 进程）。
   - `AfterTool` 时 HEAD 相对上次前进、存在非自动并入的新提交且工作区干净，
     就用那次提交的标题请求落地。
   - 用合并提交末尾的 `Aigit-Catch-Up: <main>` trailer 识别自动并入提交
     （旧式 `aigit: 并入主干` 仅保留一处过渡兼容）。
   - 后台占位仍在时不当场落地，提交标题留到之后沿用。

**“验证过的版本”（`checked_version`）**：前台 shell 进入 `BeforeTool` 时按
`(agent, tool_id)` 记下当前版本；对应 `AfterTool` 同时满足检查命令（内置列表与
`aigit-agent.check`）、执行成功（`ok == Some(true)`）且版本未变（纯主干自动并入
导致的基线变化除外）时，才记为 `checked_version`。检查通过只记版本，不在当时落地，
留到 `Unverified` 回合结束时落地。

## 落地入口与迟到事件

- 全部落地入口统一过 `may_land(actor, event)`：`Helper`（同目录子 agent）永不落地。
- `SessionEnd` 后迟到的同会话事件在入口统一拦截：只放掉自身占位，不落地也不复活会话。
- 独立工作目录里的子 agent（无活着的主会话、上级或兄弟子 agent）角色为 `Lead`，
  按同一张回合结束表决定是否落地（见 [holds.md](holds.md) 与 [subagents.md](subagents.md)）。

## 落地结果按内核现状算（`outcome::settle`）

所有入口（hook 刷新、`on-event` 经单次 `aigit dirs --status --json` 批量取状态、
回合结束等结果）共用同一个幂等函数 `outcome::settle(state, place, view)`：

- **只认最新版本的退回**：退回（`kind == "land"` 且 `state == "rejected"`）只在
  被退回的版本仍是这个改动最新版本且未被 `last_landed` 覆盖时算数。
  目录已经交了更新的版本（或改动已落地）后，旧退回立刻撤回，不再塞进工具结果，
  也不再在 `aigit agent status` 里出现。
- **环境故障与普通退回**：只认内核结构化 `detail.infra == true` 判环境故障
  （挂 `land-env:<entry>` 附注；`land_env` 警报由内核现状现算），否则挂
  `land-failed:<entry>` 待办。退回别人改动的 `kind == "revert"` 不挂给原作者。
- **自动撤回与防重排**：落成、`noop`、取消、版本前进或改动切换/关闭时自动撤掉
  旧失败话与过期 `queue-alarm:*`。同一版本在当前主干已退回，主干未动前不重排。
- **回合结束等待**：经 `aigit queue wait --settled --json` 最多等 `turnEndWait`
  （默认 20 秒，整秒）；放锁等待前先放掉本轮全部占位（见 [holds.md](holds.md)），
  重锁后核对 `hook_seq` 与会话号。环境故障按 `reported_env_entry` 每条只在
  stderr 提示一次后放行。

## 主干并入、主干退回与队列告警

- **主干退回（`landings_dropped`）**：给受影响工作目录挂 `dropped` 附注，
  提示若要撤掉用 `git revert --no-edit <提交>`。
- **主干自动并入（`caught_up`）**：按 `(agent, 路径)` 挂 `caught-up` 附注，
  与 `status` 共用 `DirState::is_idle_without_work` 判断，详见 [delivery.md](delivery.md)。
- **队列告警（`queue_alarm`）**：只给所属工作目录挂不阻断的 `queue-alarm:<entry>` 附注，
  用普通 git/代码措辞说明等待时长与瓶颈，请求结束后自动撤回。

## 冲突告诉谁

- **和主干冲突**：挂 `main-conflict` 待办（`keep = true`），全文送出一次即完成；
  回合结束冲突仍在且本轮未被续行时，挂不挂文件的 `main-conflict-again`。
  每个落地时机仍冲突就记一次数，满 3 次经 `alarms::compute` 现算 `conflict` 警报。
- **和另一个未落地改动冲突**：挂知道就行的附注，只告诉后开始的那一方；
  先落地的另一方随后转为和主干冲突。
