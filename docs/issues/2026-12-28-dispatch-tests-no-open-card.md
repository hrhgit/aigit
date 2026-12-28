---
status: open
area: aigit-dispatch
seen: 2026-12-28 windows-wsl 7ce50b61
---

# 派工的 4 条测试在主干上必现失败：接手的 agent 说“当前没有开着的任务卡”

**现象：** a_failed_card_can_be_continued、a_dispatched_sender_is_brought_back_when_its_own_card_ends、a_late_message_resumes_only_the_dispatched_session_once、a_machine_message_starts_one_fresh_session_per_key_in_a_free_directory 每次都失败。第一条的派工日志里 aigit card 报“当前没有开着的任务卡”，后两条等 120 秒也没等到卡变成 done。

**重现：** 主干 43d38e6b 上运行 cargo test -p aigit-dispatch：16 条过，4 条失败，跑了三次都一样。

**影响：** 主干的整仓测试一直是红的。真实派工会不会也这样没有试。

**已知原因：** 没查。d3ee3cdd 之后落地的改动里，2d3a6f8f（统一识别当前 agent）动过派工和任务卡，最可疑。
