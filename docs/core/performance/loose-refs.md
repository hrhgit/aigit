# 常驻松散引用直读（跳过重复刷新 `packed-refs`）

2026-12-09 实测。Linux（WSL2 ext4）、debug 构建、`AIGIT_NO_RUNNER=1`，工作目录里有一条进行中的改动；`.git/packed-refs` 里塞进 200 / 1,000 / 10,000 / 50,000 / 100,000 条已打包的 `refs/aigit/v/*` 引用，`refs/aigit/main`、`refs/heads/main` 与工作目录分支保持松散引用。

优化前，`Inside` 的 `ref_commit`、`has_ref`、`find`、`head` 每次询问都先调 `force_refresh_packed_buffer()` 重刷 `packed-refs`；优化后先直读 `<common_dir>/<ref_name>` 松散文件，只有松散文件不存在、是符号引用或指向非常规对象时才刷新 `packed-refs`。

## `strace` 统计 `packed-refs` 系统调用

| `packed-refs` 规模 | 命令 | 优化前 `openat` / `mmap` / `read` | 优化后 `openat` / `mmap` / `read` |
|---|---|---|---|
| 200 条（21.9 KB） | `status --no-plugins` | 11 次 / 9 次 / 247.8 KB | **2 次 / 0 次 / 44.9 KB** |
| 1,000 条（109.4 KB） | `status --no-plugins` | 11 次 / 20 次 / 938 B | **2 次 / 2 次 / 21 B** |
| 50,000 条（5.34 MB） | `status --no-plugins` | 11 次 / 20 次 / 938 B | **2 次 / 2 次 / 21 B** |
| 1,000–100,000 条 | `publish` / `sync` | 12 次 `openat` | **1 次 `openat`** |

剩下的 1 次 `openat` 在 `gix::open_opts` 打开仓库时发生；`status` 多出的第 2 次是查询不存在的 `refs/notes/aigit`（松散文件不存在，必须核对 `packed-refs`）。`refs/aigit/main`、`refs/heads/main` 等松散引用的全部查询均不再碰 `packed-refs`。

## 端到端耗时（15 次中位数，ms）

| `packed-refs` 规模 | `status --no-plugins`（前 → 后） | `publish`（前 → 后） | `sync`（前 → 后） |
|---|---|---|---|
| 1,000 条（0.11 MB） | 9.56 → 8.05 | 13.95 → 12.66 | 14.12 → 12.33 |
| 100,000 条（10.68 MB） | 10.15 → 9.17 | 14.98 → 14.18 | 14.20 → 17.18 |

`gix` 对大于 32 KB 的 `packed-refs` 走 `mmap` 二分查找，因此在 Linux 上端到端耗时下降约 1 ms；主要收益是把单条命令对 `packed-refs` 的反复 `openat`/`mmap`/`munmap`（以及小于 32 KB 时的整文件堆读）从 11–12 次降到 1–2 次，并减少 Windows 上对 `packed-refs` 的反复文件映射争用。
