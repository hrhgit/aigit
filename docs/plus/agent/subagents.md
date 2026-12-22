# 子 agent 归属与跨目录定位

统一称呼：**主 agent**、**子 agent**、**子 agent 的子 agent**（不再用“子会话”“孙会话”）。

## 唯一的子 agent 登记表

工作目录状态只维护一张登记表 `session.agents`：
`id -> { parent, last_seen, ended, lineage_unknown }`。

- **登记**：任何子 agent 的每一次 hook 都更新它在 `session.agents` 中的条目
  （`last_seen`、上级 `parent`，其中 `""` 表示主 agent）。
- **血缘未知也登记**：宿主载荷没带上级、查磁盘日志也查不到时，仍记入 `session.agents`，
  `parent` 记为主 agent（`""`）并标 `lineage_unknown: true`，后续 hook 不再重复扫盘。
- **dsh 缺 `delegationDepth`**：桥接省略 `parent`，核心归为主 agent（`""`），不误写成
  主会话 ID；其余带 `parent == session.id` 的载荷也会规整为主 agent。

## 存活、角色与听话规则

“谁还活着”“有没有活着的上级或兄弟子 agent”一律只读 `session.agents`，
不扫占位、`last_files`、`seen`、`writers` 或待办表：

- 别的表（占位、`last_files`、`writers`、`agent_heads` 和话的接收地址）只按 agent id 引用，
  不参与存活判断。话的接收地址保存在各自的 `to` 字段里，接收者结束后仍保留原地址。
- **`actor_role`（`ActorRole`）**：
  - 当前实现对每个 hook 调用方独立判定为 `Lead { id, is_subagent }`，不再依据 `session.agents`
    的父级/兄弟存活状态转为 `Helper`，也不会按父子关系改派通知。
- **话的接收地址**：话不再按文件最后修改者或父子关系改派。发送者写明 `to` 地址时，
  只按这些地址送；默认 `accessor` 时，由读到或改到关联文件的 agent 接收。没有独立 ID 的
  子 agent 使用主会话身份。登记表里的结束标记不会让地址失效，也不会触发自动移交。

## 统一遗忘与淘汰

- **清理**：`end_agent(id)` 清掉该 agent 的临时记录并标记结束（无移交参数）；`forget_agent(id)`
  清掉临时记录并移除登记项；原有的空操作 `forget_other_agents` / `end_subagents` 已移除。
  两者都不改写 `Note.to`、不移交待办、不改记文件作者，也不改写其他 agent 的父级。
  宿主提供的父级和结束信息只作为可选记录，不是通知投递的前提。
- **表满 512 淘汰**：优先淘汰 `ended == true` 的条目，按 `last_seen` 从旧到新经
  `forget_agent` 清除；有子级的条目暂不淘汰，以保留可用的父级记录。该表只保存宿主提供的
  关系信息，不决定谁接收通知。
- **回合与会话结束**：结束信号只影响对应会话的记录和临时状态，不会自动改派通知或把待办
  转交给其他 agent。

## 单遍目录定位（`where_dir::resolve`）

只有 `BeforeTool` / `AfterTool` 的显式写路径（`Tool::writes`）才参与跨目录路由；
只读、搜索、命令行留在宿主给的 `cwd`。

- **一遍扫完**：遍历全部写路径，按所在目录缓存 `Place::locate`（同一目录只查一次），
  按仓库 `common` 目录缓存主检出（`aigit.main`），支持一次工具调用跨多个仓库。
- **三种目标**：
  - `Target::Local(place)`：落在自身工作目录；
  - `Target::Visitor(place)`：显式写入另一个工作目录（非主检出），在目标目录记版本并
    只读报直接挂在被写文件上的话（不改目标目录的会话、`idle`、`looklog` 或其它状态）；
    跨目录多文件补丁在 `BeforeTool` 按目标目录占前台 `hold`；
  - `Target::OutsideMainWrite`：`cwd` 不在任何 aigit 工作目录里，却写入了某仓库主检出。
- **主检出警告**：主检出按规范路径相等（`same_dir`）判定（嵌套 git worktree 如
  `.claude/worktrees/agent-<id>` 不会误判）。同一遍定位收集所有受影响仓库的主检出警告，
  统一走送话队列（见 [delivery.md](delivery.md)），每条最多列 8 个路径，多的写“等 N 个”。
