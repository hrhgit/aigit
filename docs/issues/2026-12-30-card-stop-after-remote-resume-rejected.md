---
status: fixed
area: aigit-card
seen: 2026-12-30 ruihuas-MacBook-Air.local 2c526458
seen: 2026-12-30 ruihuas-MacBook-Air.local ef71b79eb8dfa481c672731eed57a827607c85e3
---

# 跨机任务卡重新开工后，执行机叫停被当成旧操作

**现象：** a_card_for_another_machine_is_taken_there_and_followed_here 中，执行机重新开工后运行 card stop <卡号> --blocked，返回 error=changed，提示结果或操作来自旧的或不同的执行轮次、目录或会话。三插件整组运行中 facts 测试目标失败，单独复跑 facts 为 10 过 1 失败，定位到本用例。

**重现：** aigit test exec -- cargo test -p aigit-card --test facts a_card_for_another_machine_is_taken_there_and_followed_here。在用例里由发卡机暂停并继续，执行机重新 start，再在执行机 stop --blocked。

**影响：** 执行机无法用这次操作记下阻塞原因。

**原因（2026-12-30 证实）：** 是测试环境造成的，程序的拒绝是对的。派工会话都带着 `AIGIT_CARD_EXECUTION`，在这样的会话里跑测试，夹具里的 `aigit card stop` 继承了外层那张卡的标记，被当成别的执行轮次。Linux 上不带这个变量时本用例通过，同一个测试程序带上任意值就报出一样的错误。 Mac 上原样导出 `ef71b79eb` 和改用运行时路径的副本都能复现，副本仅去掉 `AIGIT_CARD_EXECUTION` 后原用例通过。

**修法：** `aigit-test-kit` 起夹具命令时清掉继承来的 `AIGIT_CARD_*`，要用的用例自己再设。

**修复（2026-12-31）：** `isolate_test_env` 清掉 `AIGIT_CARD_ID` 和 `AIGIT_CARD_EXECUTION`，测试夹具和 `aigit test exec` 都不再带进外层那张卡的标记。
