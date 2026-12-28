---
status: fixed
area: aigit-dispatch
seen: 2026-12-28 windows-wsl 20073562
seen: 2026-12-28 windows-wsl 9ee2705a
---

# aigit-dispatch 续跑和叫回派活人的测试在主干上失败

**现象：** 2026-12-28 主干 `20073562e` 上，`a_failed_card_can_be_continued` 和 `a_dispatched_sender_is_brought_back_when_its_own_card_ends` 每次都失败，后一条断言里该是“第二轮”的地方是空的。同一次整套里，`a_late_message_resumes_only_the_dispatched_session_once` 和 `a_machine_message_starts_one_fresh_session_per_key_in_a_free_directory` 等满 120 秒失败，这两条没有单独查来源。

**重现：** `cargo test -p aigit-dispatch --test dispatch a_failed_card_can_be_continued`。

**影响：** 派出去的任务卡失败后续跑、做完后叫回派活的会话，可能都不正常。没在真实任务上核对。

**已知原因：** 来源是 `2d3a6f8f5`（统一识别当前 Agent），它的前一次落地上两条都通过，它落地后两条都失败。具体是哪处改动没查。

**补充（43d38e6b）：** 单独跑 `cargo test -p aigit-dispatch`，三次都是 4 条失败。除了续跑和叫回这两条，还有 `a_late_message_resumes_only_the_dispatched_session_once` 和 `a_machine_message_starts_one_fresh_session_per_key_in_a_free_directory`，都是等 120 秒没等到卡变成 done。第一条的派工日志里 `aigit card` 报“当前没有开着的任务卡”。

**修法（2026-12-28）：** 派出去的会话做完时要先认出自己是谁，才知道是哪张卡。`2d3a6f8f5` 改成只听宿主报会话号，随包四家里只有 codex 会报，所以测试里的假宿主和真实的 Claude Code、Antigravity、DSH 都认不出来。

- 派工的提示里直接写明卡号，交结果不再靠识别，报不出会话号的宿主也能用。
- Claude Code、Antigravity、DSH 的适配器都报会话号，三家各用真实会话核对过，并让 Claude Code 真的领了一张卡做完落地。
- 同一个目录里有没主人的卡时，先认会话对得上的那张。原来同一秒开的两张卡谁在前是随机的，`native_identity_owns_card_and_matches_hook_recording` 因此时好时坏。
