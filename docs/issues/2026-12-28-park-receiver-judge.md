---
status: fixed
area: aigit-test
seen: 2026-12-28 windows-wsl 3ac0a3d2
---

# 共享测试接收机无法判定放回候选

**现象：** 任务卡 `a81d0d98` 用两个真实中心复现。乙机已记下修复，放回候选的独立检出也通过了快检脚本。`aigit park status --json` 的 `parks[0].attempt.problem.reason` 仍为 `remote_runner`。乙机作者目录继续占着，两边主干都停在停下提交。

## 重现

1. 让两个中心共用一个临时裸仓库并配置同一个快检命令。甲机运行 `aigit test install --runner self`，乙机指定甲机的完整机器号为运行机。乙机作者落下坏版本，甲机同步后用快检确认来源是该落地。
2. 用测试夹具在甲机构造带 `Aigit-Park`、`Aigit-Parked`、`Aigit-Park-Check` 的停下提交。甲机用 `judge` 判为 `good` 后用 `advance` 落下，再运行 `aigit test run` 发布这次主干的通过结论。乙机先用 `hold` 占住作者目录，再通过 `aigit multi run --once` 更新主干。在线和乙机先断开再重连各跑一次，作者文件均保持坏版本，乙机的 `last_passed` 都是停下提交。
3. 乙机在占着的目录修好并 `publish`，运行 `aigit park _reconcile`。从乙机的 Git 对象找到它生成的 `Aigit-Unpark` 候选。候选以停下提交为父，包含修复，独立检出运行同一个快检脚本退出 0。
4. 乙机用 `aigit test judge --json` 判这个候选，退出 1 并返回 `error=remote_runner`。对同一个候选调用 `aigit test fast --commit <候选> --block @all --json` 返回 `fast_commit`。

**影响：** 停放交接即使顺利，作者机也无法在提交落地前取得对应候选的判定，放回和释放占位都卡住。

**已知原因：** `aigit-test` 的 `judge` 在共享测试接收机上拒绝本地判定。`fast` 只接受已进入主干历史的提交，甲机的共享结论也只覆盖已有的主干。乙机需要针对尚未落地的确切候选取得原错误与新错误的判定。

**处理：** judge 在接收机直接比较候选、原错误出现时和对照的三个提交。双中心在线及离线重连后均由乙机判过确切候选并放回。
