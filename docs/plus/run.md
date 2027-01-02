# 排队执行：`aigit run`

2026-12-31 · 已实现，[`aigit-test`](test.md) 的命令都经它跑 · [为什么拆出来](../plan-local/aigit-run.md)

**机器忙时决定哪条耗资源的命令先跑，跑的时候占好目录、分好 CPU、收拾干净。** 它不知道命令在做什么，也不判断结果。

```sh
aigit run -- cargo build -p api        # 输出和退出码原样返回
aigit run jobs --recent 10             # 正在跑、在等和最近结束的
```

装上就能用，不用登记。命令写在 `--` 后，直接交给程序，要管道等写法时用 `sh -c`。标准输入关闭，默认不限时。

| 选项 | 做什么 |
|---|---|
| `--needs <名字>` | 跑的时候要独占的东西，可重复。名字全机通用，`aigit-run` 不管含义 |
| `--as <来源>` | 在 `jobs` 里显示的来源，给调用它的插件用 |
| `--full <理由>` | 请别的插件不要改这条命令，理由原样转给它们 |
| `--json` | 命令的输出转到标准错误，标准输出只给[结果](#结果) |
| `--result <文件>` | 把同一份结果写进文件，命令的输出不改道 |
| `--timeout <秒>` | 启动后最多跑这么久，到时停掉，以 124 退出。排队不算 |
| `--submitted <毫秒>` | 按这个提交时间排先后，写 1970 年起的毫秒数。给转交别处命令的插件用 |
| `--env-stdin` | 从标准输入读命令的整份环境，写法同 `env -0`。`aigit-run` 自己仍用原来的环境 |
| `-C <目录>` | 在这个目录里运行 |

`aigit-run` 自己出错（用法不对、程序启动不了）以 2 退出，收到中断以 128 加信号退出。

### 结果

- `ok`、`passed`（退出码是不是 0）、`exit_code`、`run_ms`（从启动到退出，不含排队）。
- 被信号结束时有 `signal`，到时停掉时有 `timed_out`，命令被改过时有 `changed`。
- 没跑成时 `ok` 是 `false`，另有 `error` 和 `message`。`exec` 是启动不了，`interrupted` 是被中断。

## 谁先跑

没有名额，**要用同一个东西的才排队**，其余马上开始。

- **认得的目录。** Cargo 的编译命令按编译目录（`--target-dir`、`CARGO_TARGET_DIR`、工作目录根下的 `target`）。make、ninja、pytest，以及 go、lake、npm、pnpm、yarn 的 build、test、run、check 按工作目录。其他命令不排队。
- **`sh -c` 里的命令不拆开看。** 只有带 `--as` 时才认里面的单条命令，前面套着别的程序也认。看不懂的脚本按 `CARGO_TARGET_DIR` 或当前目录的 `target` 算。
- **短的和等得久的先跑。** 按提交时间加预计用时从小到大，同分看取号。用时未知的按在等的里面已知用时的中位数算。
- **要几样东西时一次拿齐。** 没轮到的先占着位置，后来的不能越过它。
- **嵌套的命令算在外层那一项里，** 可以用外层占着的目录和名字，也排在新来的前面。两项互相等对方时，先让一边跑完，这时手里的东西会借给对方的嵌套命令。

在等的每 100 毫秒看一次。规则的证明见 [formal](../../formal/README.md)。

## 跑的时候

- **CPU。** 开始是平常的优先级，跑满 10 秒降一档，时长每翻一倍再降一档。机器空着时照样全速，数值怎么来的见[测试怎么排](../plan-native/test-scheduling.md)。Windows 上不调。
- **目录。** 从启动前到收拾完，用 `aigit hold` 占住所在的工作目录，主干的新内容先不并进来，本目录仍可落地。占位 15 秒到期，每 5 秒续一次。没接入 aigit 的目录不占。
- **环境。** 每次给一个仓库外的临时目录（`TMPDIR`、`TMP`、`TEMP`），去掉调用者的会话、hook 和临时 git 配置。
- **收拾。** 命令退出后结束它留在后台的进程，再删临时目录。只碰自己启动的那一组和自己建的目录。
- **执行器被强行杀掉时，** 下一次 `aigit run` 或 `jobs` 替它停掉留下的进程、删掉临时目录，然后才让出位置。Windows 上进程随作业一起结束。

## 别的插件怎么接

**把命令交给它跑：** `aigit run --as <来源> --needs <名字> -- <命令>`。一轮要跑几条的，外面包一层，里面的自动算作同一项。要知道怎么结束的，用 `--result` 读，不用猜退出码。带 `--as` 时不去认当前会话，只用写明的 `AIGIT_AGENT`。

**跑之前和跑完被问一声：** 在仓库里登记 `git config aigit-run.before.<名字> v1`。每次运行 `aigit-<名字> before-run --json`，标准输入是一个 JSON：

| 字段 | 内容 |
|---|---|
| `when` | `queued` 排队前，`starting` 占好目录、马上启动，`finished` 跑完、还没让出位置 |
| `id` | 同一次运行的三次通知相同 |
| `directory`、`source` | 在哪跑，`--as` 给的来源（没写是 `run`） |
| `command`、`requested` | 实际要跑的，当初要求的 |
| `full` | `--full` 的理由，没写是 `null` |
| `nested` | 是不是在另一次 `aigit run` 里面 |
| `resources`、`command_key` | 占着的目录和名字，同一条命令在各工作目录都相同的键。写法同 `jobs`，`queued` 时还没有 |
| `agent` | 执行会话，排队前或无法确定时为 `null` |
| `exit_code`、`run_ms` | 只在 `finished` 时有 |

`queued` 要回答，其余两次的回答不看：

```json
{"ok": true, "do": "run"}
{"ok": true, "do": "replace", "command": ["cargo", "build", "-p", "api"], "note": "只编改到的包"}
{"ok": true, "do": "skip", "note": "没有改到要编的"}
```

- `note` 显示给用户，写成空的就不出声，没写时用默认的一句。写到标准错误的话也直接显示，跑完后要补一句就用它。
- 不用跑时没有命令的输出，说明就写在标准输出，退出码是 0。
- 另写的字段原样放进结果的 `changed`，`aigit-test` 用它交代[缩小了什么](test-narrow.md#结果怎么说)。
- 几家同时问，每家最多 10 秒。出错、超时或回答用不了就说一声，照原样跑。
- 几家都要改时谁的也不用，说明是哪几家。
- 被中断或没启动成的不通知 `finished`。
- 把值写成空的，就在这个仓库里停用。

## 数据

放在 `~/.local/state/aigit/run/`（或 `$XDG_STATE_HOME/aigit/run/`），每个用户一份，跨仓库。

- `jobs/`：正在跑和在等的，靠文件锁判断死活，不需要常驻程序。
- `history.jsonl`：以往用时，只往后加，超过 1 MiB 丢掉前一半。估时按仓库、相对目录、来源、命令和 `AIGIT_TEST_LONG` 等几个会改变工作量的环境变量区分，新的一次占三分之二。中断的和没跑成的不算。命令的参数不写进历史。

`jobs --json` 每项有 `id`、`parent`、`root`、`order`、`pid`、`directory`、`source`、`requested_command`、`agent`、`submitted_at_ms`、`estimated_ms`、`command_key`、`started_at_ms`、`wait_ms`、`state`（`waiting` 或 `running`）、`resources`，启动后有 `command`。`recent` 每项另有 `program`、`finished_at_ms`、`run_ms`。
