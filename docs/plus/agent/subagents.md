# 子 agent 归属与跨目录定位

## 唯一的子 agent 登记表

目录状态只维护一张登记表 `session.agents`：`id -> { parent, last_seen, ended, lineage_unknown }`。

- **登记**：任何子 agent 发来的每一次 hook 都会更新它在 `session.agents` 里的条目（`last_seen`、上级 `parent`，其中 `""` 表示主 agent）。
- **血缘未知也登记**：宿主载荷没带上级、查宿主磁盘日志也查不到时，仍记入 `session.agents`，`parent` 记为主 agent（`""`）并标 `lineage_unknown: true`，后续 hook 不再重复扫宿主磁盘。
- **dsh 缺 `delegationDepth`**：桥接省略 `parent`，内核归为主 agent（`""`），不再误写成主会话 ID；其余带 `parent == session.id` 的载荷也会规整为主 agent。

## 存活、角色与听话规则

“谁还活着”“有没有活着的上级或兄弟子 agent”一律只读 `session.agents`，不再扫 `holds`、`last_files`、`seen`、`writers` 或待办表：

- 别的表（占位、`last_files`、`writers`、`agent_heads`、话的 `owner`）只按 agent id 引用，不参与判断存活；
- **`actor_role`**：主 agent 恒为 `Lead`；子 agent 只要主会话活着、或 `session.agents` 里存在活着的直系上级、或存在活着的非下级兄弟子 agent，就是 `Helper`（不能落地，只管自己的占位与待办），否则作为独立 worktree 里的唯一活跃者成为 `Lead`；
- **归属与听话**：话挂上时看文件最后修改者，多 agent 改过归最近公共上级，找不到归主 agent；agent 自己和它的各级上级听得到它名下的话，血缘未知的子 agent 只有自己和主 agent 听得到。

## 统一遗忘与淘汰

- **单入口清理**：`forget_agent(id)`（以及标记结束的 `end_agent`）共用同一清理逻辑：把该 agent 名下的待办交给最近的活着上级（清掉 `due`/`due_tree` 避免中途插话），丢掉它名下的附注，把 `writers` 改记给上级，清掉它在 `seen`/`seen_order`/`last_files`/`holds`/`agent_heads` 的数据；`forget_agent` 还会把仍挂在它名下的子孙改挂给上级并删掉条目。
- **表满 512 淘汰**：优先淘汰 `ended == true` 的条目，按 `last_seen` 从旧到新，经 `forget_agent` 一起清全表；**只要某个中间父节点在表里还有子孙，就不淘汰它**，避免打断祖孙血缘链。
- **回合与会话结束**：主 agent 正常回合结束（`settled: true`）或会话结束时，经 `session.agents` 忘掉全部子 agent；独立子 agent 作为 `Lead` 正常结束时忘掉其余子 agent。

## 单遍目录定位（`where_dir::resolve`）

只有 `BeforeTool`/`AfterTool` 的显式写路径（`Tool::writes`）才参与跨目录路由；只读、搜索、命令行留在宿主给的 `cwd`。

- **一遍扫完，无条数上限**：遍历一次全部写路径，按所在目录缓存 `Place::locate`（同一目录只查一次），按仓库 `common` 目录缓存主检出（`aigit.main`），支持一次工具调用跨多个仓库。
- **三种目标**：
  - `Target::Local(place)`：落在自身工作目录；
  - `Target::Visitor(place)`：显式写入另一个工作树（非主检出），在目标目录记版本并只读报直接挂在被写文件上的话（不改目标目录的会话、`idle`、`readlog` 或 `hold`）；跨目录多文件补丁在 `BeforeTool` 按目标目录占前台 `hold`（复用 `cwd_place`）；
  - `Target::OutsideMainWrite`：`cwd` 不在任何 aigit 工作树里，却写入了某个仓库的主检出。
- **主检出警告**：主检出按规范路径相等（`same_dir`）判定（嵌套 worktree 如 `.claude/worktrees/agent-<id>` 不会误判）。同一遍定位收集所有受影响仓库的主检出写入警告，随后统一走送话队列（见 `delivery.md`），不再二次重扫，也去掉了旧的 8 条路径上限。
