# `aigit-disk`：实测数据、性能与测试情况

本文记录开发机上的初测占用、第一版在 20 个工作目录 / 20 万缓存文件规模下的实测耗时与进程开销，以及默认级测试覆盖的情况。总览见 `README.md`。

## 量到的（2026-12-10，本仓库的开发机）

52 个工作目录（`git worktree list`，含主检出），文件系统是 WSL 里的 ext4。这台机器上有一个每小时跑一次的清理脚本：在配好的几个根目录下找带缓存标记的目录，3 小时没动、所在的项目目录里没有进程就删；12-09 一天清出 417 GB。这个插件是它的通用版：目录从 git 那里拿，不用配根目录，也不按层数找；空间紧时不等；占用和警报在 `aigit status` 里看得见。

| 内容 | 量到的 | 说明什么 |
|---|---|---|
| 检出的源文件 | 每个目录 11.7 MB（1011 个文件） | 这个规模的仓库不用管；检出本身很大的仓库另说 |
| Rust 构建输出（`target/`） | 工作目录里的单个 1.4–13 GB；三个目录共 27.2 GB，跨目录逐字节相同的只有 1.53 GB（6%） | 合不了，只能没人用时删 |
| Node 依赖（`node_modules`） | 同一份锁文件在两个目录各装一遍，100% 相同（69 MB） | 可以只存一份 |
| Python 虚拟环境 | 两个目录各装一遍，75% 相同；不同的是编译出的 `.pyc`；启动脚本里写死了目录的路径 | 相同的部分可以只存一份；整个拷给别的目录不能用 |
| 带缓存标记的目录 | 13 块、81.4 GB、37 万个文件；同一时刻，放工作目录的地方和主仓库两处一共 87.7 GB，带标记的占 93% | 认标记就能认出绝大部分该清的 |

13 块里 9 块在工作目录里（43.7 GB），2 块在中心的数据目录里（28.8 GB，`aigit-test` 的构建目录），这 11 块、72.5 GB 是这个插件看得到的；另外 2 块在工作目录外面（8.8 GB：一个指到别处的构建目录，一个不属于任何工作目录的临时项目）。

- **目录多本身不占地方。** 52 个目录里带构建输出的只有 9 个；其余 43 个被清过，每个十几 MB（最大 81 MB），加起来 0.8 GB。清掉没人用的缓存以后，占用跟“同时在用的目录数 × 单个目录的大小”走，不跟建过多少目录走。
- **初测时写入宽限挡住了不少缓存。** 按当时默认 3 小时 `idle` 规则，平时能清 2 块、12.6 GB；空间紧时能清 10 块、约 55 GB；剩下一块 17.8 GB 有进程的程序文件在里面。平时留着的 60 GB 是 3 小时内还被写过的。当前默认 `idle=0`，不会因写入时间等待。
- **只看“目录里有没有进程”会看错。** 数据目录里有一块 11 GB 的缓存 55 小时没人写，可它所在的目录里一直有一个 30 小时前启动、没退的测试进程（它用的是另一块缓存）。清理脚本只找五层，没找到它；找到了，照“目录里有进程就留着”也会一直留着。照脚本的规则，量的那一刻只清得掉 1.6 GB。
- **哪些工具自己打标记。** cargo 的 `target/`、pytest、ruff、mypy 的缓存目录带 `CACHEDIR.TAG`；`node_modules`、`python -m venv` 建的 `.venv`、`__pycache__` 不带。
- **这台机器合不了。** ext4 不能让两个文件共用数据块（`cp --reflink=always` 报不支持），NTFS 也不能。

## 第一版性能与实测

- **被事件叫起来、还不到清的时候（`on-event` 门槛）**：找仓库走 `aigit-plugin-kit` 免子进程快路径（0 次 `git rev-parse`），读配置一次 `git config --null --get-regexp '^aigit-disk\.'`（**共起 1 个 git 进程**），再读 `state.json`、按需问剩余空间即退出，不扫任何目录、不调 `aigit`。该跑时脱开拉起 `aigit-disk sweep` 后立即退出 0，不卡事件超时。
- **一圈清理**：每个工作目录起 1 次 `git ls-files`（配了 `aigit-disk.cache` 且存在被忽略候选目录时再起 1 次 `-x` 匹配）；每块缓存遍历一次，大小、硬链接去重、最后写入时间和跨挂载点检查一次完成；只有准备真实删除前才当场重取占位和进程表。两圈不同时跑。自动清理遇锁留下 `pending`，由持锁者释放后接续。
- **`status`**：不扫目录、不建锁、不写文件，1 次 `git config --get-regexp` 读完配置与登记状态，远低于 `aigit.pluginStatusTimeout`（现默认 10 秒，初测时为 2 秒）。
- **合并（第二版）**：要读文件内容，只在手动的 `dedup` 里做，不进自动的那一圈。

在 WSL2 ext4 上运行重度测试（`AIGIT_TEST_LONG=1 cargo test -p aigit-disk --test bench_large -- --nocapture`，20 个工作目录、20 块缓存、合计 **200,020 个文件**，热缓存）：

| 操作 | 实测耗时 | 说明 |
|---|---|---|
| 一圈找、量、判断（不删，`clean`） | 1.39 s | 含加锁、扫 20 目录 20 万文件、问占位和 `/proc`、写 `state.json` |
| 预演（`clean -n`） | 1.59 s | 同套找、量、判断逻辑，不拿锁不写状态 |
| `du` | 2.50 s | 另统计 20 个工作目录的 tracked / ignored / untracked / clean / in_trunk |
| `on-event` 门槛短路 | 15.03 ms | `GIT_TRACE2_EVENT` 实测仅起 1 个 git 进程（`config`），不起 `ls-files` |
| `status` | 42.26 ms | 远低于插件状态超时上限（现默认 10 秒，初测时为 2 秒） |

## 清理修复后重测（2026-12-27）

同一 20 工作目录夹具，WSL2 ext4，Git 2.56.1。下面的旧值来自上表，本轮为最终代码连续三次结果。

| 操作 | 旧值 | 本轮中位数 | 本轮范围 |
|---|---:|---:|---:|
| `clean`（不删） | 1.39 s | 0.849 s | 0.820–3.00 s |
| `clean -n` | 1.59 s | 0.820 s | 0.776–1.05 s |
| `du` | 2.50 s | 0.804 s | 0.756–1.24 s |
| `on-event` 门槛短路 | 15.03 ms | 3.86 ms | 3.73–6.06 ms |
| `status` | 42.26 ms | 10.18 ms | 10.10–14.47 ms |

第一轮 `clean` 花了 3.00 秒，该轮造样本也用了 9.42 秒。后两次造样本分别用 4.05 秒和 3.88 秒，`clean` 回到 0.849 秒和 0.820 秒。慢值未复现，单次慢值的原因未确认。短路三次都只启动了一次 Git `config`。

有预算压力时，`tests/sweep_races.rs` 在 4 块和 8 块两种规模下持续改写其中一块。其余块仍清完，Git 工作树列表（含最初发现）分别不超过 5 次和 9 次，预算重算只测量大小。历史基准的 20 万文件场景全部处于 `idle` 宽限期内，测量不删除时的耗时。

## 要测的情况（已全部由默认级集成测试覆盖）

1. 被忽略、带标记、没人用的目录被清掉；同一个工作目录里的 `.env`、没带标记的被忽略目录、没人管的文件原样留着（`tests/clean_rules.rs`）。
2. 带标记但没被 git 忽略的目录不动；标记文件开头不是那行签名的不算（`tests/clean_rules.rs`）。
3. `aigit-disk.cache` 配了 `node_modules`：各层的 `node_modules` 都清；没配时不动，`du` 里列在“其它被忽略的”（`tests/clean_rules.rs`）。
4. `hold`、打开缓存文件和执行路径挡住清理；只停在工作目录里的终端不挡缓存清理；在工作目录里运行 `aigit disk clean` 时命令自己不算占用（`tests/inuse_and_space.rs`）。进程表不完整时普通缓存清理使用可见进程，`clean --now` 和 `prune` 继续要求完整表（`tests/process_access.rs`）。
5. 空间紧时：刚写过、此刻没人用的被清，最久没写的先清，回到线以内就停；此刻在用的不动，没得清时出 `low_space`，空间回来后撤掉；连着 3 圈删不掉出 `clean_failed`，修好后撤掉（`tests/inuse_and_space.rs`）。
6. 清到一半被杀：下一圈先清空 `trash/`；工作目录里没有多出改了名的目录，`aigit status` 里没有多出改动（`tests/edge_and_events.rs`）。
7. 缓存和数据目录不在同一个文件系统：原地删；缓存是软链接不动并报 `link`；里面挂着别的文件系统的判定由单元测试覆盖（`tests/edge_and_events.rs`、`src/measure.rs`、`src/inuse.rs`）。
8. `clean -n` 什么都不改，每一块都说清为什么清、为什么不清（`tests/clean_rules.rs`）。
9. 普通事件来得密：`interval` 之内只跑一圈、不起 `ls-files`；空间紧且上一圈清出过东西时不等；`closed` 和 `landed` 绕过间隔立即检查；失败后仍按 `interval` 冷却；手动清理遇锁返回忙（`tests/edge_and_events.rs`）；事件在清理中、放锁前或放锁后到达都能触发完整后续一圈（`tests/event_handoff.rs`）。
10. 没装时 `status --json` 给 `installed: false`；`status` 不扫目录、不建锁、不写文件（`tests/install_status.rs`）。
11. 自动整圈失败（工作目录 index 写坏等）：记入 `round_failure`，失败后 `interval` 内 `on-event` 不重起，连着 3 圈出不带 `dir` 的 `clean_failed` 且 `aigit status` 可见，修好跑成后清除；`state.json` 损坏时 `status` 报 `state` 错误、自动一圈重写恢复（`tests/edge_and_events.rs`）。
12. 缓存目录里包含本仓库工作目录（如 `aigit-disk.cache = tmp` 且 `tmp/try` 是工作目录，或中心缓存含工作目录）：`du`、`clean -n`、`clean --now` 均保留并标 `worktree`，未提交文件原样留着，同规则配中但无工作目录的旧目录照常清掉（`tests/clean_rules.rs`）。
13. `prune` 全部六条留下原因（`main`/`locked`/`open_change`/`held`/`open`/`cwd`/`dirty`/`not_in_trunk`/`other_ignored`/`recent`）、`-n` 预演不动盘、跟主干留有“并入主干”合并提交也能删、未并入主干但内容已在主干（含主干后改或同行合并）可删而未落地提交不删、清缓存不重置目录最近写入时间、删后保留分支且已关改动和其它目录不受影响、`git worktree remove` 不加 `--force` 拒绝报错、以及与 `aigit setup` 联动（有清单作证的 hook 随目录删，挡下 `.env`、手改过的配置、旧安装没清单的、安装前就有的同样内容的配置、插件目录里多出或被软链接替换的文件（含上层目录换成软链接）、同一路径重建的工作目录，预演后又改的实跑时挡住，`du` 单列生成物），另覆盖软链接/跨仓库替换工作目录不误删他目录、移动检出与损坏清单保护自定义生成物根、目录暂存但文件还原 / `status.showUntrackedFiles=no` / `skip-worktree` / `assume-unchanged` / 进行中 `rebase` 与 `bisect`、评估到 `stage` 之间确定性替换、移动后中断经 `clean`/`prune -n`/重跑恢复、以及持久 `disk/preserved/` 找回（`tests/prune_rules.rs`、`tests/prune_setup.rs`、`tests/prune_safety.rs`、`tests/prune_recovery.rs`）。
