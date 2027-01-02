# 冲突回放复用共用层

2027-01-02。按负责人要求，先在离线回放中直接用共用库和日常编译入口。用实际文件和测试结果核对选择，用等待和 CPU 时间核对代价。对真实冲突如何拆分落地仍在讨论。[先分析还是先验证](routes.md)

## 准备同一批文件

[读取程序](../../crates/aigit-git/examples/route_sources.rs)通过 aigit-git 打开一次仓库，按路径读取指定提交和第一父版。[回放脚本](trials/route_sources.py)在一批内保留两版文件内容，切换时也处理新增和删除。样本仅含普通文件，遇到执行文件、链接或子模块会明确报错。Rust 初始的整仓导出仍用 git archive。

[对照脚本](trials/route_read.py)跑两轮，第二轮反转顺序。逐场重新从 Git 取、沿用原 Git 命令但每批只取一次、每批只用一次共用库，三种做法都计入首次读取和写文件。逐场核对文件路径、内容和执行位，Go 还核对传给搜索的每个文件的两版内容。计时排除核对、清理和编译。下表是每轮合计的均值，单位为毫秒。

| 场景 | 逐场取 | 按批取 | 按批用共用库 | 逐场 CPU | 按批 CPU | 共用库 CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Go，10 批 50 场 | 7693 | 2652 | 1658 | 5736 | 1675 | 1052 |
| Rust，同一提交切换 6 次 | 729 | 255 | 35 | 462 | 155 | 26 |

Go 两侧累计 918 个文件、2,285,885 字节。按批取已省掉大部分等待，在这个基础上共用库再省约 0.99 秒。Rust 5 个路径里有一个新增，两侧共 9 个文件、92,845 字节。以前每次切换先查列表，再逐个 git show。共用程序一次读完，6 次切换平均合计省 694 毫秒。

## 选择文件和跑 Go 测试

[对照](trials/route_warm_go.py)沿用[按需检查](route-types.md)的 50 场。每批用共用库读两版，10 批一共花 258 毫秒，四组共用这次读取。下表从每场准备目录开始计，含选文件、构建和实际执行测试。各组按场轮换先后，选出的文件和旧表逐项一致，各运行并通过 456 个用例。

| 做法 | 等待合计（秒） | CPU 合计（秒） | 单独构建次数 | 包测试次数 |
| --- | ---: | ---: | ---: | ---: |
| 先查名称 | 41.70 | 67.04 | 146 | 50 |
| 先查名称，加编译复用 | 50.23 | 68.11 | 146 | 50 |
| 按需查类型 | 30.65 | 41.93 | 15 | 50 |
| 按需查类型，加编译复用 | 30.14 | 39.60 | 15 | 50 |

按需检查了 131 个候选，跳过 130 次。两组带复用的搜索共用临时存档，每场先跑的一组只取回 2/50，后跑的一组取回 50/50。估计真实重复率需要另采数据。

另取 48 个不同组合，Go 自带包缓存已预热。每批只复制并校验日常辅助程序，从空测试程序存档开始。两对都交换先后，每组核对了 446 个实际执行的用例。首次运行，普通 Go 共等 19.10 秒，共用入口新存 48 次共等 23.32 秒。重复时分别等 19.42 和 17.94 秒，48 次全部取回。各存一次再取一次的总等待多 7.14%，CPU 从 53.08 秒变为 52.77 秒。按本次平均首次多花 88 毫秒、每次取回少等 31 毫秒估算，累计取回约 3 次可抵消首次开销。这个次数会随机器负载、测试项目和编译环境改变。[上轮 Go 对照](route-warm-go.md)

用[新版测试](trials/route_behavior.py)复查这 48 个组合，36 个通过，5 个编不过，7 个用例执行失败。10 批完整新版均通过。两次复测的所有非时间字段都和[旧表](trials/testdata/route-behavior.jsonl)一致。新增测试可能要求一起暂缓的功能，需要结合当前功能要求解释。测试覆盖不到的行为仍可能漏掉。

## Rust 编译和报错判断

[回放](trials/route_rust.py)固定提交 c1c2fb5ee 和父版，沿用[内核用例](route-rust.md)，普通 Cargo 和仓库的 .aigit/warm 各自使用独立编译目录。两次采集各有两轮，每轮从空存档开始，轮换先后。切回编过的版本每次采集有 6 对，计入重新运行测试。机器同时有其他工作，两次负载差异明显。

| 场景 | 第一次普通 / 共用（秒） | 第二次普通 / 共用（秒） |
| --- | ---: | ---: |
| 首次切父版再回新版，合计 | 5.55 / 4.35 | 13.39 / 9.81 |
| 切回已编版本，每次平均 | 2.69 / 0.60 | 5.94 / 1.05 |
| 切回已编版本，每次平均 CPU | 4.47 / 0.53 | 5.60 / 0.72 |
| 另一个空编译目录，已有存档 | 14.63 / 1.12 | 43.78 / 2.32 |
| 源码原样重跑 | 0.38 / 0.41 | 0.64 / 0.72 |

另一个目录每轮都取回 137 项。每次采集有 32 次通过，保留新测试换回旧实现时 4 次报缺方法，改坏断言时 4 次实际运行并失败。核对了存档计数、新旧程序摘要、还原前后的测试结果。首次从空存档编译仍可能要几十秒。

第二次给 4 次缺方法的 Cargo 原始输出接上[共用诊断](../../aigit-plus/aigit-diagnostics-kit/examples/route_diagnose.rs)，单次同时查 9 个路径，另花 0.263 至 1.750 秒，平均 CPU 0.353 秒。依赖图每次从当时的临时目录离线解析。不对运行时断言失败作编译归因。

- 历史版本有 19 个测试入口在 aigit-test-kit 包目录外，实测时的工作区有 20 个。[共用库](../../aigit-plus/aigit-diagnostics-kit/src/cargo.rs)原来遇到一个就放弃整仓判断。现在，失败的包本身带有这样的入口，或它依赖这类包时，仍报未知。无关包可以继续查。测试插件和 Agent 共用这个判断。
- 4 次都排除了命令行包的 main.rs。内核的 5 个实际改动和它依赖的存储包文件仍有可能相关。Cargo.lock 和根目录 README.md 标为未知。这个检查只能判断包之间的编译依赖，无法直接定位同一包内应暂停的文件。

## 采样记录

按[采样插件](../plus/sample.md)记录每次采集结束的本机时间、被测回放版本、用时和逐次结果。同一场景的两次 Rust 记录可用 aigit sample compare 对照，负载和运行顺序对单次耗时的影响见上表。

| 场景 | 采样编号 |
| --- | --- |
| 文件准备对照 | 7OAWEBSU52OWIVIWVLCCXJQ3WO |
| Go 选择组合 | YGT7UX4P2K2Y37XETPJSPDZE5O |
| Go 首次保存和取回 | YGWLTE4SXKRHABJVFYUOBA5DAE |
| Go 补跑新版测试 | O7YABT3IVZE5B6EWJJUEI6HEVV |
| Rust 第一次 | YATEAWLP37SY4VYIR4ABMRMPYQ |
| Rust 第二次，附报错判断 | J3OBBIS7VRCPWHFNCVP6WKQZUL |

## 复测

Mac arm64，Rust 和 Cargo 1.100.1、Go 1.27.5、Git 2.56.1、Python 3.14.7。采集时外层设置了 GIT_CONFIG_COUNT，历史测试子进程清除 GIT_* 和 AIGIT_*，独立临时仓库共用其中的编译存档。保留历史 Git 对象，预先备齐离线依赖和[日常编译辅助程序](../plus/test-warm.md)。以下命令从仓库根目录运行，输出文件用新路径。

```sh
trial=docs/plan-native/trials
out=$(mktemp -d)
sources=target/debug/examples/route_sources
aigit run -- cargo build --locked --offline -p aigit-git --features read --example route_sources
aigit run -- cargo build --locked --offline -p aigit-diagnostics-kit --example route_diagnose
aigit run -- go build -o "$out/types" "$trial/testdata/route_types.go"
aigit run -- go build -o "$out/symbols" "$trial/testdata/route_symbols.go"
aigit run -- python3 -B "$trial/route_read.py" "$sources" > "$out/read.jsonl"
aigit run -- python3 -B "$trial/route_rust.py" --compare --sources "$sources" --diagnose target/debug/examples/route_diagnose > "$out/rust.jsonl"
aigit run -- python3 -B "$trial/route_warm_go.py" "$out/go.jsonl" --collect "$out/types" "$out/symbols" --sources "$sources" --clean-store > "$out/go.log"
aigit run -- python3 -B "$trial/route_warm_go.py" "$out/client.jsonl" --client --sources "$sources" > "$out/client.log"
aigit run -- python3 -B "$trial/route_behavior.py" --winners "$trial/testdata/route-adaptive.csv" --sources "$sources" > "$out/incoming.jsonl"
aigit sample history --doc docs/plan-native/route-shared.md --json
```
