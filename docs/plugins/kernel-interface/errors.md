# 错误码总表

内核每次拒绝都返回固定 JSON 形态：

```json
{"ok": false, "error": "<错误码>", "message": "<给人看的中文说明>", "data": null}
```

无附加数据时 `data` 为 `null`（不是 `{}`）。经 `aigit request` 返回时外层另加 `"protocol": 2`。

## 请求与协议错码

以下错误码由内核 `request::handle` 及 `request::check` 返回：

| 错码 | 什么时候报 | `data` |
|---|---|---|
| `reconcile` | 核对主干时发现候选已落地但排队未结算，停止本次请求。升级时也报此码：格式 1 旧记录和主干核对不符；格式 2 库里既没有 git 里还在的 `last_main`，又没有主干引用（主干挪过了 `last_main` 不报：升级在 `last_main` 上重算，收尾时照普通核对跟上；`last_main` 已被 git 清掉的，从主干引用重算）。 | `null` |
| `protocol` | `protocol` 不是 `2`（缺失视作 `1`，过大整数按比中心新拒） | `{"protocol":<请求值>,"oldest":2,"newest":2}` |
| `usage` | 缺字段、顶层或嵌套字段类型不对、写了不认识的顶层参数或 `with`/`expect`/`changes.events`/`publish.dir`/`who` 键、参数组合互斥、传了已去掉的旧操作或旧参数、或改动前缀匹配多个改动 | `null`；改动前缀歧义时为 `{"candidates":[<改动号>…]}`（最多 10 个） |
| `changed` | `expect` 条件写与现状不符（含写了不存在的提交） | 与 `expect` 同键给出当前值：`{"latest"}`、`{"queued":true}`、`{"main"}`、`{"queue"}` 或 `{"version"}` |
| `not_found` | 找不到指定的改动、版本、队列条目、落地或提交 | `null` |
| `invalid` | 改动号格式不合法（`publish` 要求 8..=64 位小写 hex；前缀须十六进制）、版本提交父提交数不是 1、基线不在主干历史、缺 `Aigit-Change`、`Aigit-Label` 格式错、或提交已属另一改动 | `null`；基线不在主干历史时为 `{"base","main"}` |
| `submodule` | 版本相对基线改了子模块或内嵌仓库指向 | `{"paths":[<路径>…]}` |
| `bad_name` | `Aigit-Machine`、`Aigit-Agent`、`aigit.machineName` 或请求 `who` 对象写法不对 | `null` |
| `closed` | 向已关闭改动 `publish` 或 `enqueue` 落一版 | `null` |
| `replaced` | `enqueue` 落一版比该改动排着的条目或未撤回落地更旧 | `{"by":<条目号>,"version"}` 或 `{"landed":<落地提交>,"version"}` |
| `reverted` | `enqueue` 撤回一次已被撤回的落地 | `{"landing","by":<撤回提交>}` |
| `empty` | `enqueue` 退回到当前主干本身 | `null` |
| `not_on_main` | `enqueue` 退回目标不在主干第一父提交线上 | `{"to","main"}` |
| `not_fast_forward` | `advance` 未带 `shared: true` 时主干不在 `commit` 第一父提交线上且未传 `merge: true`；带 `shared: true` 时 `commit` 不是当前主干的后代 | `{"main"}` |
| `landing_outside` | `advance`（未带 `shared: true`）区间内提交带落地说明行（`Aigit-Change`/`Version`/`Revert`/`Rollback`/`Rollback-Upto`） | `{"commits":[<提交>…],"main"}` |
| `unrelated` | `advance`（`merge: true`）提交与主干无共同祖先 | `{"main"}` |
| `conflict` | `advance`（`merge: true`）提交与主干合并冲突 | `{"paths":[<路径>…],"main"}` |
| `main_moved` | `advance` CAS 试满 5 轮仍遇并发移动主干 | `null` |
| `no_main` | 主干引用缺失且无对应 `main` 分支可建，或建引用失败 | `null`；引用锁忙时为 `{"detail":<git 原话>}` |
| `bad_ref` | `refs/aigit/main` 是符号引用或引用名不合法 | `null` |
| `path` | 改到或冲突涉及非 UTF-8 路径、或树编辑遇到非法路径 | `null` |
| `nested` | 尝试获取已被 `AIGIT_LOCKS` 中存活祖先进程持有的排他锁 | `{"lock","path","pid"}`（`pid` 是持锁进程号） |
| `git` | 底层 git 库或 git 进程调用失败 | `null`；更新引用时引用锁忙为 `{"detail":<git 原话>}` |
| `db` | SQLite 读写失败或库内记录损坏 | `null` |
| `io` | 文件系统读写失败 | `null` |
| `json` | JSON 序列化或反序列化失败 | `null` |

## 中心生命周期与升级错码

以下错误码在打开、建立或升级中心（而非 `request::handle`）时由内核库返回：

| 错码 | 什么时候报 | `data` |
|---|---|---|
| `not_a_repo` | 目录不在 git 仓库里 | `null` |
| `not_initialized` | 仓库尚未建中心（缺 `.git/aigit/state.db`） | `null` |
| `exists` | 已有中心再跑 `init --main <别的分支>` | `null` |
| `no_branch` | `init` 时 HEAD 分离未给 `--main`，或指定分支不存在 | `null` |
| `name` | 仓库已有叫 `aigit/main` 的分支，与主干简写重名 | `null` |
| `format` | `state.db` 格式号不是 `3`（格式 1、2 提示升级）或缺少 `meta` 表（`Store::open_with` 与 `Store::init` 统一报 `format`；`init` 对无任何表的空库仍放行重建） | `null` |
| `active_queue` | 格式 1→3 升级时队列仍有未结束条目（过渡；格式 2 的队列不用排空） | `{"active_count","entries":[…]}` |
| `upgrade` | 格式 1 或 2→3 升级检查或迁移失败（过渡） | `null` |

命令行自己的错码（如 `aigit queue cancel` 的 `cannot_cancel`、找不到插件的 `plugin_not_found`、工作目录层的 `not_a_workdir`/`odd_head`/`worktree_missing`/`unresolved`/`stale`）不在上表内，内核不返回它们。
