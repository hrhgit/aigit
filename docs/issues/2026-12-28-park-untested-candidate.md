---
status: fixed
area: aigit-core
seen: 2026-12-28 windows-wsl 30820345c
seen: 2026-12-28 windows-wsl 3ec5b9bd
seen: 2026-12-28 windows-wsl 7bab3009
---

# 停下和放回的普通落地能换成未经判定的树

**现象：** 任务卡 `24576e68` 在临时仓库用本次构建的 `aigit` 复现。`enqueue` 接受停下的已判版本并返回 `landed`，主干上的实际树和已判的树不同。前者用 `cc -std=c99 -Werror=implicit-function-declaration -fsyntax-only app.c` 退出 1，提示 `newer` 未声明，后者退出 0。

**停下时重现**

1. 在临时中心跟踪 `api.h` 和 `app.c`。`api.h` 的 `stable()` 返回常量，`app.c` 包含头文件并调用它。甲落地修改 `api.h`，让 `stable()` 引用未声明的变量，并新增有效的 `newer()`，记此时主干为 H。
2. 用 `git merge-tree` 在 H 上去掉甲的落地，另取目录编译通过。根据停下设计，用 `git commit-tree` 制作父提交为 H 的版本，并通过 `aigit request` 的 `publish` 记下该版本，省略 `dir`。最后一次读取主干仍得到 H。
3. 丙此时执行 `aigit land`，只改 `app.c`，把调用改成 `newer()`。
4. 用 `aigit request` 的普通 `enqueue` 落停下版本，带 `Aigit-Park` 与 `Aigit-Parked` 尾注。传 `expect.main=H` 时返回 `usage`。传 `expect.queue=null` 时返回 `landed`，实际提交的父提交是丙的落地，头文件已恢复且 `app.c` 仍调用 `newer()`。检出该树再编译即可复现。

**放回时重现（任务卡 `0871972b`）**

1. 在临时中心跟踪 `api.h`、`b.c`、`c.c`。两个调用文件都用 `old_api()`。落地把接口改名为 `new_api()`，编译两个调用文件都失败。用 `publish` 与普通 `enqueue` 停下升级，记此时的主干为 H。
2. 在 H 上合回升级并适配 `b.c`，编译只剩 `c.c` 失败。再适配 `c.c`，编译通过。发布父提交为 H 的放回版本，重读主干仍得到 H。
3. 另一目录执行 `aigit land`，只新增调用 `old_api()` 的 `late.c`。此时主干仍提供旧接口，三个调用文件均能编译。
4. 普通 `enqueue` 带 `Aigit-Unpark` 尾注。传 `expect.main=H` 返回 `usage`，改传 `expect.queue=null` 返回 `landed`。实际主干的父提交是新增 `late.c` 的落地，实际树比已判的放回树多了 `late.c`。用 `cc -std=c99 -Werror=implicit-function-declaration -fsyntax-only b.c c.c late.c` 在实际主干上编译，因 `late.c` 仍调用 `old_api()` 退出 1。使用的 `aigit` 版本为 `0.4.0 (0505145b)`。

## 测试失败时重现

任务卡 `24a82a95` 用真实 `aigit` 和 `aigit-test` `0.4.0 (7bab3009)` 在临时仓库核对了 JUnit 报告。

1. 甲落地修改 `feature.py`，把 `VALUE` 从 `old` 变成 `new`，记此时主干为 H。`primary` 只在 `new` 时失败。`secondary` 按 `consumer.py` 的规则验值，此时规则接受两种值。`primary` 单条重跑在坏侧两次失败、好侧两次通过，`aigit-test` 记为 `failing`，来源为 H。
2. 用旧树造父提交为 H 的停下版本。独立检出后编译和两条测试都通过。发布后最后一次读主干仍为 H。
3. 丙只落地 `consumer.py`，把规则改成只接受 `new`。此时主干上仍只有 `primary` 失败。
4. 普通入队传 `expect.main=H` 返回 `usage`，传 `expect.queue=null` 返回 `landed`。检出实际主干，编译及 `primary` 通过，`secondary` 因丙的改动失败。

登记一个退出 127 的 `pre-land` 插件复测时，队列在候选结论里记下 `decision="pass"` 和 `infra="crash"`，仍落下同一棵测试失败的树。[候选检查的故障规则](../plugins/pre-land.md#规则与故障)

**影响：** 停下步骤的事后核对仅检查牵连文件。丙只改 `app.c`，集合只有 `api.h`，所以不会再算一轮，主干继续编译失败。放回时同样可能留下无法编译的主干，并写下表示放回完成的尾注。

**已知原因：** 普通落一版的 `enqueue` 只接受 `expect.queue`。队列会按执行时的主干重新合并版本，入队前读到的主干和版本原来的父提交都不会约束落地时的候选。详见[写请求与 expect](../plugins/kernel-interface/writes.md#enqueue)。

**怎么修的：** 内核不用改，设计选错了请求。`advance` 不带 `merge` 时只接受接在当前主干后面的提交，主干动过就回 `not_fast_forward`，主干保持原样。停和放回改成 `git commit-tree` 加 `advance`，被拒就按新主干重算重判。用上面停下的步骤重跑：丙抢先落地后，判过的提交被拒，主干没动，重算的那份编译不过所以不停。丙改回后再落，主干正是判过的提交，放回也走通。见[具体设计](../plan-native/park.md#停的步骤)。
