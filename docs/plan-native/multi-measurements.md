# 多机同步的实测和复现

2027-01-02。以下保留八项优化前的历史测量。新旧构建的[汇合实测与复现](multi-join.md)另列。对应[安全条件和开销下限](multi-proof.md)。先看最值得省的两项。

- 空闲时，本机中心的查询进程占两组同步服务 CPU 的约八到九成。降低查询频率有收益，也会增加发现变化的等待。能保证最后一次变化一定唤醒时，才可能把单纯为发现变化做的空查全省掉。
- 连发四次时，若允许中间两次稍等，四包可合成两包，实验中协议字节少了 22.86%。发送端 CPU 在 Mac 和 Linux 分别少了 42.77% 和 37.45%。若每次都必须立即发送，Lean 证明这四包一包也省不了。

这些数字来自临时仓库，现行服务的参数没有调整。三组本机实验分别量两套完整服务、单个查询进程和单个发送程序。跨机器实验单独核对传输结果。

## 条件

| 环境 | Mac | Linux |
| --- | --- | --- |
| 系统和处理器 | Darwin arm64 | Linux x86_64 |
| Git | 2.56.1 | 2.56.1 |
| 已安装的 aigit-multi、aigit-versions | 0.4.0 c44397d6 | 0.4.0 c44397d6 |
| 已安装的 aigit | 0.4.0 0cbbb370 | 0.4.0 c44397d6 |
| 各次样本 | [multi-mac.jsonl](trials/multi-mac.jsonl) | [multi-linux.jsonl](trials/multi-linux.jsonl) |

程序由运行时的 PATH 选择。临时 HOME、固定 Git 身份与提交时间、独立初始提交 10、SHA-1 格式。被测程序不继承外层的 `GIT_CONFIG_COUNT`、仓库、跟踪设置或用户的 Git 配置。两机的 aigit 构建不同，系统、负载和时钟粒度也不同，只在同一台比较前后。除另有说明，列中位数，方括号为最小到最大。

## 本机两套完整服务

[脚本](trials/multi_daemon.py)在每台机器上独立建两座中心和一个裸仓，各做三次。`aigit.onEvent` 和 `aigit.status` 只登记 multi，`remote=origin`、`notify=true`、`AIGIT_NO_RUNNER=1`。使用独立的普通全局配置文件，避免设备文件的时间戳变化触发重连。订阅稳定后等 3 秒，再空闲 65 秒。随后做五轮，每轮两边先后改同一个文件，各发布一次。等对方读到这次提交、机器号和原文才开始下一轮。最后核实两边各自的本机文件仍在、主干没移动且有对应的冲突事件。

| 每次实验两套服务合计 | Mac | Linux |
| --- | ---: | ---: |
| 空闲 CPU，占一个核 | 4.071% [1.375, 4.258] | 2.797% [2.720, 2.874] |
| 其中本机中心查询进程占空闲 CPU | 88.905% | 79.670% |
| 空闲末尾常驻内存合计 | 35.219 MiB | 44.758 MiB |
| 空闲期间新增 Git 命令 | 0、0、0 | 0、0、0 |
| 双向活跃段时长 | 12.375 秒 | 12.114 秒 |
| 活跃 CPU，占一个核 | 36.676% [36.414, 38.086] | 37.229% [36.910, 37.809] |
| 活跃末尾常驻内存合计 | 38.922 MiB | 46.516 MiB |
| 活跃期间新增 Git 命令 | 497、529、508 | 482、508、506 |
| 第一轮发布后至对方可见，6 次 | 616.408 ms | 562.754 ms |
| 后四轮发布后至对方可见，24 次 | 2723.866 ms | 2715.339 ms |
| 30 次里的最长等待 | 2866.538 ms | 2852.828 ms |

两边各有 1 个 `aigit-multi run`、1 个 `aigit-multi wait`、1 个 `aigit request --stream`，空闲截面合计 6 个。脚本等短命子进程退出再取样，依赖这版的进程结构。CPU 是两次截面之间进程本身与已回收子进程的用户时间和系统时间之和。Mac 读 `proc_pid_rusage` 并换算时钟单位，Linux 读 `/proc`。常驻内存按截面相加，可能重复计算共享页，不能作为峰值。Git 次数按服务树内的 Trace2 `cmd_name` 计，排除编辑和观察命令。观察也会带来机器负载。

可见时间从本机发布命令返回开始，到对端查询首次返回准确版本为止，含观察间隔。两边依次发起，未模拟公网延迟。默认推送间隔 2 秒。实测最长等待不能作为以后每轮的承诺。

## 单独改变本机查询频率

[脚本](trials/multi_poll.py)复用一个 `aigit request --stream`，调用与[同步等待循环](../../aigit-pro/aigit-multi/src/daemon.rs)相同的 `{"op":"main","on_disk":true,"protocol":2}`。先核对主干和机器号。三种频率轮换顺序，每段 10 秒，各三次，逐次核对主干、事件序号和机器号都没变。只计查询进程 CPU。

| 10 秒的 CPU 时间 | Mac | Linux |
| --- | ---: | ---: |
| 不查询 | 0 ms | 0 ms |
| 每秒 1 次 | 13.143 ms | 10 ms |
| 每秒 10 次 | 98.414 ms | 110 ms |
| 从 10 次降到 1 次的降幅 | 86.65% | 90.91% |

Linux 计时粒度约 10 ms。0 表示没测到增加。查询立即完成且只有轮询时，刚错过一次的最坏发现等待从 0.1 秒变成 1 秒。这个比例只适用于上表中的进程。

这次测量时本机等待通常每 100 ms 检查中心和配置。[订阅正常且无欠推](../../aigit-pro/aigit-multi/src/notify.rs)时，每 60 秒用已有快照处理定时工作，普通轮询默认 5 秒。[发送端](../../aigit-pro/aigit-multi-kit/src/notify/subscription.rs)先登记再读，空闲约每 250 ms 看引用文件的变化。任何一项没启动新 Git，都仍可能消耗 CPU。

## 从第 10 版到第 14 版

[Lean 生成五组计划](../../formal/AigitFormal/Multi/Trials.lean)。每版更换一份文件内容、目录树和提交，新增三个不同对象。第 11 版在接收方读到第 10 版之后、订阅请求送到之前发布。这样重放了先读后登记的漏报顺序，真实发送程序会核对并发来第 11 版。后几次在上一份回执到达前更新，发送程序收到回执后可把变化合并。

[本机管道重放](trials/multi_subscription.py)每台五轮，每轮五组，轮换顺序，共 50 组。发送方是实际 `aigit-multi wait --connected`。接收端为测试程序，逐批查协议、前后引用和包头对象数。保存时用 `git index-pack --strict` 和带旧值的 `update-ref`。最后核对完整提交顺序、每版文件内容并做 `git fsck --strict`。四个非空场景都到 `122e71162e21a963c7f49503512d067696aa3840`。

| 计划 | 收到的位置 | Git 对象数 | Git 包字节 | 双向协议字节 |
| --- | --- | ---: | ---: | ---: |
| 保持空闲 | 10 | 0 | 0 | 278 |
| 每次立即发 | 11、12、13、14 | 12 | 1010 | 1995 |
| 允许 12、13 等到 14 | 11、14 | 12 | 946 | 1539 |
| 11 已保存，回执未送达，重连 | 11、14 | 3 + 9 | 946 | 1706 |
| 11 尚未保存就断开，重连 | 11、14 | 3 + 12 | 1167 | 1927 |

空闲组订阅握手后再观察 5 秒，没有启动新的 Git。协议字节含握手、头、包、请求与回执，不含操作系统或 SSH 开销。断开一组中，测试程序故意不写第一批，重连只报告已核实的位置。因此最后都取到完整历史，保存前中断多发了三个对象。

| 每次立即发 → 允许合批 | Mac | Linux |
| --- | ---: | ---: |
| 发送端 CPU，含已回收子进程 | 27.236 → 15.587 ms | 26.126 → 16.342 ms |
| 发送端 Git 调用 | 4 → 2 | 4 → 2 |
| 最后一包中最早的变化到收齐 | 7.516 → 22.510 ms | 5.645 → 14.285 ms |

CPU 来自 `wait4`，包含发送端启动和关闭。计时包含脚本逐笔更新引用的间隔。两组的输入和最终历史相同，允许等待的时间不同。CPU 和协议字节的降幅只适用于这份小样本。

[跨机重放](trials/multi_link.py)在 Mac 和 Linux 之间通过 SSH 双向各跑五组，[十组结果](trials/multi-link.jsonl)与各自本机重放一致。接收端起初独立创建第 10 版，其他对象只从对端取得。测试外层用 JSON 和 Base64 传递控制信息及包，断开重建的是订阅程序，外层 SSH 保留。它用于核对内容和重连，不用于估算原生 SSH 的性能。

优化前的[真实读线程测试](../../aigit-pro/aigit-multi/src/notify/receive.rs)另用模拟发送方，确认协议里的 `received` 只代表验收并入队。处理方尚未取件时，发送方已按序收齐 11 到 14 的四份回执，本机跟踪引用仍为 10。这里对象已在本机，包体为空。队列里保留四项引用变化。现在只在对照试验中给四格，正式每来源一格，另计已取和入格前的批次。[积压条件](../issues/2027-01-02-multi-receipt-backlog.md)和 [Pipe 证明](../../formal/AigitFormal/Multi/Pipe.lean)说明了为什么仅靠传输回执无法限定本机积压。

## 怎样复核

从仓库根运行。第一条用 Lean 4.36.0 生成计划，检查证明和保存的样本，无需安装被测程序或连接远端。输出的 `formal/.lake/multi-summary.txt` 有每项的中位数和范围。

```sh
aigit run -- bash formal/check.sh
t=docs/plan-native/trials
plan=formal/.lake/multi-trials.json
aigit run -- python3 -B "$t/multi_report.py" "$plan" "$t/multi-mac.jsonl" "$t/multi-linux.jsonl" --link "$t/multi-link.jsonl"
```

新测需要能在 PATH 找到 Git、aigit、aigit-multi 和 aigit-versions。在两台机器上分别运行以下命令。每台将该机结果保留为一份文件，复算时使用与各自结果对应的双机记录。

```sh
t=docs/plan-native/trials
plan=formal/.lake/multi-trials.json
out=formal/.lake/host.jsonl
aigit run -- python3 -B "$t/multi_subscription.py" "$plan" --rounds 5 > "$out"
for i in 1 2 3
do
  aigit run -- python3 -B "$t/multi_daemon.py" >> "$out"
done
aigit run -- python3 -B "$t/multi_poll.py" >> "$out"
aigit run -- python3 -B "$t/multi_report.py" "$plan" "$out"
```

双向只需在其中一台运行一次，将 `HOST` 换成可连接的另一端。脚本将计划和实验脚本送到另一端临时目录，在该端也通过 `aigit run` 执行。只使用临时裸仓库。

```sh
aigit run -- python3 -B "$t/multi_link.py" "$plan" -- ssh HOST > formal/.lake/link.jsonl
```

### 源码侧定向回归

本次在 Mac 通过以下 80 项。两组单元测试各 27 项、10 项，另外六组各 17、15、5、3、2、1 项。包括五种主干分叉、草稿和交接、消息与派工回执、测试结论复用、通知重连、双方冲突、传输与本机处理的先后。部分测试运行 Go 插件。覆盖这些用例的执行顺序，未跑全仓测试或真实断电。

```sh
aigit run -- cargo test -p aigit-multi --lib -- --test-threads=1
aigit run --full "核对多机现状单、落地记录和跨语言格式" -- cargo test -p aigit-multi-kit --lib -- --test-threads=1
aigit run -- cargo test -p aigit-multi --test all -- exchange_model:: notify:: facts::transfer:: daemon_and_events::event_driven_sync_across_two_machines_and_locks --nocapture --test-threads=1
aigit run -- cargo test -p aigit-multi --test all -- trunk_yield:: trunk_main_conflict:: versions_sync:: --test-threads=1
aigit run -- cargo test -p aigit-multi --test all -- shared_tests::same_commit_retests shared_tests::a_different_runner shared_tests::changing_the_runner shared_tests::tests_can_travel shared_tests::a_side_landing --test-threads=1
aigit run -- cargo test -p aigit-test-kit --test handoff delivery_golden -- --test-threads=1
aigit run -- cargo test -p aigit-test-kit --test handoff -- handoff_fetches_fixed_version_after_source_publishes_a_new_draft source_machine_snapshot_drops_handoff_and_shrinks_after_takeover --test-threads=1
aigit run -- cargo test -p aigit-agent --test all delivery_golden
```
