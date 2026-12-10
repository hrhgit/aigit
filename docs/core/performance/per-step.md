# 每一步的开销

2026-12-07 实测。WSL2 上的正式版程序，插件 `aigit-agent` 每次工具调用之后都要调一次的几条命令，新旧两个程序挨着交替跑，每项 30 次取中位数，跑两遍。“之前”是提交 594e5a0。

| | 之前 | 现在 |
|---|---|---|
| 10 个文件：`publish --path` / 完整 `publish` / `status` | 56 ms / 53–57 ms / 5–6 ms | 19 ms / 16–20 ms / 3–6 ms |
| 2000 个文件：`publish --path` / 完整 `publish` / `status` | 76–80 ms / 74–81 ms / 4–5 ms | 33–42 ms / 35–39 ms / 3–4 ms |
| 插件，写文件之后（10 / 2000 个文件） | 68 ms / 88–92 ms | 20–23 ms / 36–42 ms |
| 插件，只读工具之后 | 7.5–8 ms | 3.4–3.7 ms |
| 插件，跑命令之后（10 / 2000 个文件） | 67–78 ms / 89–101 ms | 26–28 ms / 50–53 ms |
| 写文件之后起的 git 进程 | 6 个和 3 个 `sh` | 2 个 |

省下的时间按大小：

- **SQLite 关闭时不整理 WAL。** 原来每条命令退出时把 WAL 写回主库再删掉，下一条命令又重建。现在关闭时留着 WAL，攒到 64 页由 SQLite 自己整理（见 `../storage.md`）。
- **自己的内部引用不经 `git update-ref`。** 记版本移动的是 `refs/aigit/*`，直接由编进来的 git 库写（见 `../platforms.md`），不再每次起 git 进程。移动时不写提交人：算提交人要读时区数据库。
- **建表语句不每次都跑。** 表结构的指纹记在 `user_version` 里，对得上就跳过。
- **`publish` 不等事件落盘。** 它只把已经落盘的事件交出去（`"on_disk": true`），剩下的由 `sync`、`land` 交（见 `../merge.md`）。原来每次 `publish` 为交事件做一次完整落盘。（现行规则已改为回答前统一按事件水位落盘：这次请求写出的事件在回答离开前先落盘，写请求不再接受 `on_disk`，见 `../../plugins/kernel-interface/README.md` 的“核对主干、排队与落盘”；命令行 `aigit publish` 事后读事件仍带 `on_disk: true`。）
- **少打开一次仓库、少读一次 HEAD。** 找数据目录时打开的仓库留着接着用；HEAD 是普通文件时直接读。语句用缓存。
- **插件不起 git。** 原来每步 `git rev-parse` 两次、`git config` 一次。现在找仓库自己读 `.git`（遇到 `GIT_DIR` 一类环境变量、`core.worktree`、在 `.git` 里面等情形照旧问 git）；HEAD 用 `publish` 和 `status` 新加的 `head` 字段；配置用到才读。

还剩下的：四个进程（插件、aigit、`git add`、`git write-tree`）各一两毫秒的启动；2000 个文件时 `git add` 读索引、`write-tree` 写树约十几毫秒。要再快得在进程里改索引、写树，这次没做。

git 库关掉时（`AIGIT_NO_LIB=1`）只有 SQLite 和插件这两部分。
