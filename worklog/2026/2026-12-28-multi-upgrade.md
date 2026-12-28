# aigit-multi 换版后为何停在 not_running

2026-12-28，任务卡 3d05fe0d。现场为 WSL 上的 `/srv/aigit`，时间按本机 PST 记。代码核对到 `43229b33`。只读现场，实验用临时仓库和复制的程序。

**根因**　旧程序检测到换版后正常退出，把启动新程序的责任留给下一条匹配订阅的本机事件。systemd 对退出码 0 不重启。手动启动前唯一的新事件是接入目录的 `dir_connected`，multi 没订阅它。即使投递程序处理了这条事件，也不会调用 multi。

## 现场证据

| 本机时间 | 观察 |
| --- | --- |
| 05:30 左右 | `~/.local/aigit/current` 指向 `0.4.0-43229b33`，安装历史上一项为 `0.4.0-cba81cbe`。 |
| 05:30:24 | `journalctl --user -u aigit-multi-703cbce850738fa1.service` 和 `.git/aigit/multi/daemon.log` 都有时间戳 1798464624，旧 PID 3265844 写“程序文件已更新，常驻同步程序退出（下一次事件将拉起新版本）”。`systemctl --user show` 为 `ExecMainStatus=0`、`NRestarts=0`、`ActiveState=inactive`、`UnitFileState=enabled`。 |
| 05:30:55 | `aigit events --json --since 737` 的第 738 条（1798464655）为 `dir_connected`，路径 `/home/user/aigit-cards/aigit-c72e2d/1`。上一条 737 是 05:28:48 的 `closed`，下一条 739 是 05:37:14 才接入的目录 2。 |
| 05:31:08 | `ps -p 2141123 -o pid,lstart,args` 显示 `current/bin/aigit-multi run --background start`。PID 与 `daemon.lock` 内容一致，`/proc/2141123/exe` 指向 43229b33 的程序。此时距退出 44 秒。 |

`git config --get-all aigit.onEvent` 有 multi，`git config --get-all aigit.multi.events` 只有 `opened version closed landed reverted main_advanced`。查阅时 `aigit plugin ls --json` 显示同一清单，程序路径经 `current`，`behind=0`、`failed=null`。手动启动后的 `aigit multi status --json` 为 `running=true`、`paused=false`、`service=true`。这里的 service 表示已登记登录服务。

**证据范围**　事件序号和时间能确定这 44 秒里没有匹配事件。订阅配置是事后读取的，两版代码的默认清单相同。按这份配置推断，738 被过滤。现场没有逐次回调记录，不能从事后的 `behind=0` 反推当时调用过谁。临时仓库验证了这份配置下的实际投递结果。

## 谁负责启动

以下 multi 文件均在 [aigit-pro/aigit-multi/src](../../aigit-pro/aigit-multi/src/)。

- **换版**　[release/install.sh](../../release/install.sh#L762) 原子切换 `current`，更新安装历史、路径和技能。它没有逐仓库启动同步。[exe.rs](../../aigit-plus/aigit-plugin-kit/src/platform/exe.rs#L33) 尽量保留启动路径里的 `current`。文件身份、长度或修改时间变了再核对内容，读不到或内容相同都不会触发退出。[daemon.rs](../../aigit-pro/aigit-multi/src/daemon.rs#L139) 在首轮后、唤醒时及轮次结束后检查，`exit_for_upgrade` 在 283 行只记日志、清常驻元数据并返回成功，随返回释放锁。
- **事件**　[install.rs](../../aigit-pro/aigit-multi/src/install.rs#L388) 按 [lib.rs](../../aigit-pro/aigit-multi/src/lib.rs#L68) 的六种事件登记。[投递程序](../../crates/aigit/src/plugin/events/mod.rs#L63) 按种类取批次，空批次可推进游标，见 138–172、351–381 行。只有匹配的批次才调用 `on-event`。[main.rs](../../aigit-pro/aigit-multi/src/main.rs#L201) 排空输入，[events.rs](../../aigit-pro/aigit-multi/src/events.rs#L9) 发现锁忙或已暂停就成功返回，否则由 [daemon_support.rs](../../aigit-pro/aigit-multi/src/daemon_support.rs#L113) 脱开启动 `run --background event`。回调成功即能确认投递，无须等同步成功。
- **登录**　现场单元与 [service.rs](../../aigit-pro/aigit-multi/src/service.rs#L47) 一致，`ExecStart` 经 `current` 执行 `-C /srv/aigit/.git run --login`，`Restart=on-failure`，挂在 `default.target`。enabled 让用户管理器启动该目标时拉起服务，目标已在运行时不会因正常退出再拉一次。已有用户管理器下再开一个登录会话也未必重新启动目标。
- **其他入口**　[install.rs](../../aigit-pro/aigit-multi/src/install.rs#L195) 的 `multi install` 在首轮后启动后台，[control.rs](../../aigit-pro/aigit-multi/src/control.rs#L63) 的 `start` 清暂停并等到锁被占用。现场换的是程序包，直到手动 start 才走这条路。常驻中的轮询和远端通知只唤醒已有进程，见 [daemon.rs](../../aigit-pro/aigit-multi/src/daemon.rs#L303)。[alarms.rs](../../aigit-pro/aigit-multi/src/alarms.rs#L112) 对未暂停且锁空闲的状态报 `not_running`，查询本身不启动。

## 临时仓库复现

在 `/tmp/multi-3d05fe0d.gPl88g` 下隔离 HOME、XDG、TMPDIR、PATH 和 Git 配置。把两版的 `aigit`、`aigit-multi`、`aigit-versions` 复制到假安装树，PATH 和 AIGIT_EXE 指向假 `current/bin`。最初只复制前两个，安装因缺版本提供方失败，补齐后成功。未运行 setup、未安装用户服务。直接执行单元的 `run --login` 参数，systemd 的行为取自现场日志。

新建 main 空提交和本地裸远端 origin，执行 `aigit init`、`git config aigit-multi.pollInterval 1`、`aigit multi install origin`。为单独测试登录入口，先在实验仓库 `multi stop`，再用 `git config --unset aigit-multi.paused` 清暂停。每次切换先建临时软链，再用 `os.replace` 替换 `current`。用 status、事件序号、锁内 PID、`/proc/<pid>/exe` 和裸仓库引用核对。

| 操作 | 实测 |
| --- | --- |
| 从 cba81cbe 启动 `run --login`，切到 43229b33 | PID 2534969 写同一条升级日志，退出 0。状态为 `running=false`、`daemon_version=null`、`not_running`。锁文件仍留旧 PID，判断运行看锁是否被占用。 |
| 只执行 `aigit connect ../w`，等 1 秒再执行 `aigit plugin run` | 仅有事件 1 `dir_connected`，交出 0 个事件，multi 的 `behind=0`、`failed=null`，仍报 `not_running`。 |
| 在 w 新建文件并 `aigit publish` | 事件 2、3 为 `opened`、`version`。显式 `plugin run` 交出 2 个事件，PID 2536424 运行 43229b33，裸远端出现 `refs/aigit/v/7c6b1260…/cb923022…`。另一次只用 connect、publish，省去显式投递，结果相同。 |
| 换到字节相同的另一份 cba81cbe，再换到 43229b33 | 2.5 秒后旧 PID 2538296 仍在。切到不同内容才退出 0。 |
| 手动 `multi start --json` 后再执行 `run --login`，随后切回 cba81cbe | `started=true`，PID 2536662。登录进程退出 0，原 PID 继续运行。切回后等 3 秒，原进程退出，`plugin run` 交出 0 个事件，再报 `not_running`。 |
| 另一次暂停实验进程 PID 2541836（SIGSTOP），切换版本，发布新版本，等投递完成再 SIGCONT | 事件 7 `version` 到达时旧进程仍持锁，`behind=0`。恢复后旧进程检测换版退出 0，再跑 `plugin run` 交出 0 个事件，仍报 `not_running`。 |

因此，**换版后停住有条件**。程序内容确实改变且旧进程检测到变化时会退出。若之后没有匹配事件，或者唯一匹配事件在放锁前已确认，就可能一直停着，远端单独有变化也叫不醒它。最后一行是独立复现的时序，现场 738 在退出后才产生且种类不匹配。普通闲退另有放锁后复查事件的逻辑，换版分支没有，见 [daemon.rs](../../aigit-pro/aigit-multi/src/daemon.rs#L169)。

## 手动启动后的登录和升级

下次用户管理器启动登录服务时，若原后台已退出且同步仍启用，`run --login` 会经 `current` 启动，由 systemd 管理。若后台仍持锁，登录进程最多等 1 秒，仍忙就退出 0，服务不会接管现有进程。两次启动可以短暂重叠，同一仓库只有一个常驻持有 `daemon.lock`。见 [main.rs](../../aigit-pro/aigit-multi/src/main.rs#L187)、[daemon.rs](../../aigit-pro/aigit-multi/src/daemon.rs#L92) 和 [lib.rs](../../aigit-pro/aigit-multi/src/lib.rs#L129)。`run --once` 另走 `round.lock`。

手动启动的进程也监视 `current`。下次更换不同内容时，它仍会正常退出，仍需后续匹配事件、重新启动登录服务或手动 start。实测的切回旧版就是这条路径。

## 建议与验收

**让检测到换版的常驻程序直接启动新程序。** 在 `daemon.rs` 把各处换版返回汇到一个交接点，保存 `ExeWatch::path()` 和仓库位置，结束旧轮次、清旧元数据、释放旧上下文和锁，再从保存的路径执行 `-C <common_dir> run`，保留原启动方式。不要在切换后重新用 `invoked_exe()` 找路径，旧进程与新文件的身份已不同，可能退回旧版路径。新进程按现有入口复查配置、抢锁并跑首轮，若事件已抢先拉起则按现有规则退出。

在插件共用库的 platform 层封装进程替换。Unix 用 `exec` 保留 PID 和 systemd 的管理关系，Windows 启动新进程后结束旧进程。交接失败应报路径和错误，不能写成已换版。只在换版时多做一次启动，正常轮询无需增加检查。单改 systemd 重启策略覆盖不了手动后台，扩大订阅也解决不了无事件的情况。

- 改 [daemon_upgrade_and_health.rs](../../aigit-pro/aigit-multi/tests/daemon_upgrade_and_health.rs#L66) 的升级用例。原测试在退出后发布新版本并显式投递，要求 PID 改变。改为切换后不发本机事件，核对实际程序路径、新版本和首轮同步，再从另一端写入验证能拉回。Unix 验证 PID 保留，另测启动失败、同内容和不可读文件。
- 加入上述持锁时投递和仅接入目录两种顺序，确认无需再发布就能同步。保留 [plugin_subscriptions.rs](../../crates/aigit/tests/plugin_subscriptions.rs#L65) 的过滤与游标验证，以及 [daemon_and_events.rs](../../aigit-pro/aigit-multi/tests/daemon_and_events.rs#L11) 的事件启动、互斥和闲退验证。
- 用临时仓库分别跑 `run --login` 和 `start`，检查重复登录、暂停、卸载及换版时并发启动。保留 [service.rs 测试](../../aigit-pro/aigit-multi/tests/service.rs#L61) 的暂停登录断言。另在隔离用户管理器验证 Unix 换版后服务仍 active，再更新 [使用说明](../../docs/multi/usage.md#L71) 和升级日志。

本次只做现场核对与临时仓库实测，实验进程已停止。未改实现，未运行 Cargo 测试或实际重启服务。
