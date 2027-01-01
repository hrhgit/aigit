# aigit-files

插件用 Go 写，和 Rust 写的 `aigit-disk` 共用同一份文件类别声明。

`aigit files` 解释当前工作目录中 Git 已忽略的文件。它还检查声明为私密、却已被跟踪或未被忽略的文件。
查看和报警都只读，无需先登记插件，不输出文件内容或大小。

## 声明

可以提交两份可选的规则文件。文件必须是可读的普通文件。

- `.aigit/files/private` 标记绝不能删、绝不该进版本的文件，如本地密钥和环境文件。
- `.aigit/files/cache` 标记没人用时随时可删、能重新生成的缓存。

写法和 `.gitignore` 相同。路径相对于工作目录根，支持注释、`!` 反选、目录模式和 `**`。
例如 `.aigit/files/private` 可写成：

```gitignore
# 本地密钥
/secrets/
*.key
!example.key
```

每份规则独立匹配，Git 原有的项目、全局和仓库忽略规则负责决定哪些文件被忽略。
私密声明本身不会让 Git 忽略文件。同一路径命中几种依据时，采用表中最靠前的一项。

| `class` | `by` | 依据 |
|---|---|---|
| `private` | `declared` | `.aigit/files/private` |
| `cache` | `declared` | `.aigit/files/cache` |
| `cache` | `tag` | 被忽略目录顶层的合法 `CACHEDIR.TAG` |
| `cache` | `config` | 多值 Git 配置 `aigit-disk.cache` |
| `generated` | `config` | 多值 Git 配置 `aigit.generated` |
| `generated` | `manifest` | 绑定到本工作目录的 `aigit-generated.json` 认领的路径 |
| `unclassified` | `null` | 没有分类依据 |

两种 Git 配置也用 Git 的忽略语义匹配。标记检查沿用磁盘插件的签名，
只查看 Git 折叠出的被忽略叶目录。生成物类别说明依据来源，清理资格仍由磁盘插件单独核对。

## 查看与报警

- `aigit files [--json]` 查看当前工作目录。用 `aigit -C <目录> files` 换目录。
- `aigit files install [--json]` 登记 `aigit.status`，此后 `aigit status` 汇总报警。`aigit setup` 默认会登记。
- `aigit files uninstall [--json]` 撤掉登记。两条命令的 JSON 都是 `{"ok":true,"installed":…,"changed":…}`。
- `aigit files status [--json]` 主动检查中心接入的各个工作目录（含主检出），即使尚未登记也可执行。

展示沿用 Git 的目录折叠。同一目录混有不同类别或依据时，目录行只概括分类相同的其余文件，
其余逐项列出。私密文件始终逐项显示。文字先列私密，再列未分类，缓存与生成物各汇总一行。

`files --json` 的成功输出形如：

```json
{"ok":true,"dir":"/work/demo","items":[{"path":"target","kind":"dir","class":"cache","by":"declared"}],"exposed":[{"path":".env","tracked":false}]}
```

`path` 相对于工作目录根，目录在 `kind` 中标为 `dir`。非 UTF-8 路径额外给出十六进制
`path_raw` 字段，目录根路径同理可有 `dir_raw`。不可读或非普通声明文件报 `config`。

`status --json` 给出 `installed`、`registration` 和 `alarms`。每个发现问题的工作目录
各有一条 `private_exposed` 报警，带 `dir`、`since`、总数 `total` 及最多五条 `exposed`
示例。检查失败时给出 `files_check_failed`，其它目录继续检查。无有效私密声明的目录跳过文件扫描。
状态查询通过 Git 列出本机工作树，并读取接入标记 `aigit-dir-id` 识别已接入的目录。
`since` 是本次发现问题的 Unix 秒数，插件不保存报警起始时间。

尚未忽略的私密文件应加进 `.gitignore`。已经跟踪的先用 `git rm --cached` 取消跟踪，
再加入忽略规则。旧内容仍留在 Git 历史里。

## 耗时

本机 Linux，Git 2.56.1，`target/debug` 构建。各场景预热一次，取随后三次端到端墙钟耗时的中位数。

| 场景 | 命令 | 中位数 | 三次范围 |
|---|---|---:|---:|
| 10 万个被忽略文件，100 个私密文件，其余为声明缓存 | `aigit files --json` | 0.400 秒 | 0.372–0.407 秒 |
| 10 个工作目录，每个约 2,000 个文件，其中一个私密文件未被忽略 | `aigit files status --json` | 0.099 秒 | 0.074–0.100 秒 |

生成样本、两组测量、Git 分段对照和清理合计约 9 秒。完整枚举 10 万文件约 0.060 秒，
折叠枚举约 0.001 秒。初版端到端约 1.03 秒，分段计时的两次 Git 规则匹配合计约 0.73 秒。
`check-ignore --stdin` 的输出逐条刷新，管道来回唤醒占了大头。现在用隔离临时目录中的
文件承接标准输入输出，Git 命令和 NUL 分隔协议照旧，命令结束即清理临时目录。

## 边界和后续

插件不会删、移动或修改工作目录文件，也无法阻止直接运行 `git clean -X` 或
`git worktree remove`。报警在查询状态时产生，没有事件订阅、落地前检查或 Git hook。

`aigit-disk` 读取同一份文件分类声明。被忽略的目录可声明为缓存，缓存里有私密文件则整块保留。直接运行 `cargo clean` 不读取这些声明。

## 第三步留底（待确认，未实现）

2027-01-02 草案建议用本机配置 `aigit-files.keep` 声明目录，也可提交 `.aigit/files/keep` 公开目录名。由插件先装好 Git 忽略并核对跟踪状态，再启用。留底排在私密之后、缓存和生成物之前，磁盘清理保留相交的整块。现有私密和缓存声明仍沿用上面的规则。

建议每轮结束只保存有变化的文件，历史放在独立 Git 库，排除项目版本、主干及 GitHub。同步默认关，按目录打开，只走自建私有多机远端的专用库。首次记版本、强制暂存和并发写入的限制见[声明与入口缺口](../plan-native/files-history.md)。冲突、撤回、彻底删除及验收见[留底设计](../plan-native/files-retention.md)。
