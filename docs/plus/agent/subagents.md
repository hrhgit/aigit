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

- 别的表（占位、`last_files`、`writers`、`agent_heads`、话的 `owner`）只按 agent id 引用，
  不参与存活判断（JSON 字段 `owner` 保持原样）。
- **`actor_role`（`ActorRole`）**：
  - 主 agent 恒为 `Lead`；
  - 子 agent 只要主会话活着、或 `session.agents` 里有活着的直系上级、或有活着的非下级
    兄弟子 agent，就是 `Helper`（不落地，只管自身占位与待办）；
  - 否则作为独立工作目录里的唯一活跃者成为 `Lead`。
- **归属与听话**：话挂上时看文件最后修改者，多 agent 改过归最近公共上级，找不到归主 agent。
  agent 自己和各级上级听得到它名下的话；血缘未知的子 agent 只有自己和主 agent 听得到。

## 统一遗忘与淘汰

- **单入口清理**：`forget_agent(id)` 与标记结束的 `end_agent` 共用同一清理逻辑：
  把该 agent 名下的待办交给最近活着的上级（清掉 `due`/`due_tree` 避免中途插话），
  丢掉它名下的附注，把 `writers` 改记给上级，清掉它在 `seen`/`seen_order`/`last_files`/
  `holds`/`agent_heads` 中的数据；`forget_agent` 同时把挂在它名下的子孙改挂给上级并删条目。
- **表满 512 淘汰**：优先淘汰 `ended == true` 的条目，按 `last_seen` 从旧到新经
  `forget_agent` 一起清全表；**只要某个中间父节点在表里还有子孙，就不淘汰它**，
  避免打断主 agent → 子 agent → 子 agent 的子 agent 血缘链。
- **回合与会话结束**：主 agent 正常完成回合（`TurnDisposition::Complete`）或会话结束时，
  经 `session.agents` 忘掉全部子 agent；独立子 agent 作为 `Lead` 正常完成时忘掉其余子 agent。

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
