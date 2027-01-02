---
status: fixed
area: aigit-agent
seen: 2026-12-30 claude-code-dev ecec018b
---

# 后台还在跑也算空闲之后，约九条测试的预期没跟着改

**现象：** 54e23598 起，主会话停下就标成空闲，后台任务只影响占位和落地。一批测试仍断言 idle 为空，或要求等后台结束才交待办，所以一直失败。

**重现：** cargo test -p aigit-agent --test all，看这几处：holds::turn_end_with_running_background、holds_codex_replay 两条、holds_edges::unknown_host_bg、landing_reverted::v15_v27、landing_signals::background_turn_end、landing_turn_end::turn_end_lands_when_unknown、subagent_turn::subagent_with_active_background、agent_w16_w21::w16。

**影响：** 这一批一直是红的，占位和落地真出问题时看不出来。

**已知原因：** holds.rs 的断言已核对，和 54e23598 的行为相反。其余几条按失败信息归在一起，改预期时要逐条确认，占位和落地的断言应保留。

**处理：** 旧测试随旧实现移除，TestABackgroundRunKeepsTheTreeStableAndLeavesTheSessionFree、TestChildrenAndTasks 分别核对空闲、占位和落地。
