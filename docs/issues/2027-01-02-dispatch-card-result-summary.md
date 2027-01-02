---
status: fixed
area: aigit-dispatch
seen: 2027-01-02 ruihuas-MacBook-Air.local 7fc805e4
---

# 派工批量回报测试仍要求先查发卡人会话

**现象：** batch::reporting_several_pending_cards_asks_for_one_agent_summary 预期 status --summary --json 和两次 tell，实际只调用两次 tell。

**重现：** cargo test -p aigit-test-kit --test dispatch batch::reporting_several_pending_cards_asks_for_one_agent_summary，全组和单独跑均复现。

**影响：** 派工回归有一项失败，需要与发卡结果投递的现行约定一起核对。

**已知原因：** 56ecb3b93 的 aigit-card/notify.go 改为直接给原会话留结果，取消发卡人会话查询。

**解决：** 2027-01-02，这是 56ecb3b93 有意改的行为，结果一律留给原会话，不用先查它在不在。断言改为只有两次 tell。
