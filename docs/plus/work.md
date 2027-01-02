# 工作记录（`aigit-web` 的首页）

负责人 2026-12-27 定：先做好一件事，方便看各个 agent 现在和过去的工作。原来的总览搬到 `/overview`，叫“仓库状况”，内容和动手的按钮不变，见 [web.md](web.md)。

## 怎么看

心里只有一条线：**仓库里正在做、做过哪些任务，分别影响了哪些目录和文件。**

- 不按机器分组，以**仓库任务（任务卡）**为行、名下各次请求为段、下面圆点为落地；多机时在任务行上标注机器名。纯问答且未改文件的会话不占主视野。
- 左侧是**活跃目录树（影响范围）**，只聚合同时间窗口内被任务触及过的目录与文件（自动压缩单链子目录）。悬停或选中某条任务时，目录树实时高亮它实际改过和预计要改的范围；点击任意目录或文件，时间轴立刻过滤出影响这片区域的任务。
- 每条任务行同时带出 1–2 个聚合后的目录标签与文件数，不点开也能一眼感知影响面。
- 顶上的波形是每段时间有几个任务在动。拖动游标回看过去任意时刻的仓库任务与影响范围。
- 点任务看任务卡全貌（目标、边界、怎样算做完、预计 vs 实际文件、落地提交、关联任务与轮次列表）；点某一段看那一轮的原话与回复。
- 时间线和清单两种显示方式，今天和两周两个范围。窄屏默认用清单。按 `/` 搜索，按 `Esc` 清除搜索与目录筛选。

## 几条规则

- **落地不等于做完。** 请求的状态和落地分开画：一段是一次请求，下面的圆点是一次落地，挨得近的合成一个带数字的点。
- **上面只放要人处理的事。** 要人决定的事（和“仓库状况”同一份），以及和主干冲突、一小时以上没有动静的改动。
- **正常的不写。** 只用两种颜色：绿色是正在做，红色是要人处理，其余是灰的。段太窄就不写字，停上去看。每台机器先列 6 个会话，更早的收成一行。
- **不知道就写不知道。** 没有请求记录时，标题不说有没有会话在做。没看到结束的请求画斜线。别的机器超过 15 分钟没同步，之后的时间画成“不知道”。还没上报过请求的机器写明要装新版。
- **不按时间猜归属。** 落地按会话号，再按那一版记下的时间，对到当时那次请求。落地排队拖到下一次请求开始以后也不会对错。对不上的改动单独列在那个会话的线上，没有会话号的归到“来源未知”。

## 页面文件

工作记录的 `work.html`、`work.css`、`work.js` 和两页共用的 `base.css` 在 `aigit-plus/aigit-web-kit/page/`，由该目录的 `page.go` 用 `go:embed` 直接嵌入，供 `aigit-web` 和 `aigit-site` 共用，并把 `base.css` 拼在 `work.css` 前面。仓库状况页和问题记录页在 `aigit-plus/aigit-web/src/page/`。服务准备 `/app.css` 时把 `base.css` 拼在 `app.css` 前面。

改动开着不等于有人在做：开了一小时以上的改动，波形和时间轴只算它头尾各一分钟。

## 接口

| 地址 | 给什么 |
|---|---|
| `GET /api/work` | 最近 14 天的总表，原话和回复只带前 400 个字符 |
| `GET /api/turn?agent=&session=&start=` | 本机一次请求的全文，找不到是 404 |
| `GET /api/stream` | 多一种 `work` 推送，只带第几版（`rev`），页面收到再取总表。连上时先推一次，没变化不推 |

`/api/work` 的字段，只加不改：

- `time`、`since`、`repo`、`errors`、`decisions`。`recording`：装没装 `aigit-agent`。
- `has_overview`、`has_conflicts` 表示有没有仓库状况页、是否计算冲突。`aigit-web` 两项都为真，[aigit-site](../multi/site.md) 两项都为假。
- `machines`：`machine`、`name`、`local`、`site`、`written`（最后同步）、`main`、`ahead`、`behind`（和共有主干差几次，算不出是 `null`）、`turns`（报没报过请求）、`sessions`（`at`、`count`）。注销的不列。
- `tasks`：仓库任务列表（按活跃度与最近动静倒序），包含全部手写卡、自动卡、`queued` 排队卡、跨机同步来的卡，以及裸站点等场景下未建卡但有实际改动的兜底项（不含纯问答）。每项含卡的目标与元信息、`files`（预计路径）、`actual` / `actual_total`（实际影响文件，含落地与冲突汇总）、`conflict`、`turns`、`landings`、`changes`。
- `sessions`：`machine`、`agent`、`session`、`dir`、`title`、`turns`、`changes`、`cards`（保留兼容）。
- `sessions[].cards` 是按开始时间排列的[手写任务卡](card.md)。先按机器和会话号匹配，找不到时用同一机器上唯一匹配的目录。没有卡时是空数组。会话名优先用最新的目标。点开请求看与它重合、开始最晚的卡，目标、结果、预计和实际文件都能搜。
- `sessions[].turns`：`start`、`end`、`state`、`last_seen`、`text`、`reply`（含义见 [turns.md](agent/turns.md)）、`landings`。
- `sessions[].changes`：没对上请求的，或还开着的改动。`change`、`title`、`start`、`end`、`open`、`conflict`（和主干撞的文件）、`landings`（没对上请求的）、`turn`（来自哪次请求的 `start`，不知道是 `null`）。
- `landings`：`commit`、`time`、`subject`、`files`（最多 200 个）、`files_total`、`shared`（进没进共有主干，没接多机是 `null`）、`conflicts`、`rejected`。

## 数据从哪来

| 内容 | 来源 |
|---|---|
| 任务卡 | 本机问 `aigit card ls --all --summary --json`，带上次的 `revision` 核对是否需要重算。暂时查不到时保留上次的卡并显示报错。裸站点读每台机器的 `fact-card` |
| 本机的请求 | `aigit agent turns --since N`，按 UTC 整天计算起点，换日重新取数 |
| 别的机器的请求和会话标题 | `aigit message turns --skip-local-turns`，保留各机上报的会话标题 |
| 本机的会话标题 | 和目录忙闲共用一次 `aigit agent sessions`，读取 `tags.title` |
| 改动、冲突、落地 | 中心的事件，只读新的 |
| 落地的标题和文件、主干差几次 | git，读过的留着 |

工作记录和总览在同一轮里拿，复用同一批新事件，没有页面连着时暂停定时刷新。本机请求、各机报告、任务卡分别用上轮的 `revision` 发起条件查询，回答 `unchanged: true` 就沿用各自的列表。任务卡摘要省略重复的请求和回复，点开原文时由 `/api/turn` 提供本机记录。相同落地提交、同一对主干提交的差距在一轮中只查一次。

`aigit-plus/aigit-web/history.go` 读事件和缓存，`aigit-plus/aigit-web-kit/` 的 `work.go`、`tasks.go` 和 `git.go` 供 `aigit-web` 与 `aigit-site` 共用，负责把请求、改动、落地和卡对成一张表，并由 `aigit-web-kit/work_test.go` 读取同一批[输入和预期输出](../../aigit-plus/aigit-web-kit/samples/work.json)核对整张表。服务测试在 `aigit-plus/aigit-web/tests/work.rs`。

## 还没做

- 一个会话派给另一个会话的活挂在原来那次请求下面。现在各占一条线，因为没有可靠的来源。
- 请求里读过、写过哪些文件。`aigit who` 按文件查得快，按会话查要翻全部记录。
- 搜索只找得到原话和回复的前 400 个字符。
