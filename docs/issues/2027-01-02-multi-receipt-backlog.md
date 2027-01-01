---
status: open
area: aigit-multi
seen: 2027-01-02 ruihuas-MacBook-Air.local a6e5610d
---

# 订阅读线程可以连续确认多批，本机尚未处理的引用变化没有固定上限

**现象：** 暂停取件，模拟对端每批都等待收件回执。读线程已经按序确认 11 至 14，四批变化都在本机队列里，跟踪引用仍在 10。实测为四批，未观测到实际机器耗尽内存或丢数据。

**重现：** 在 Unix 上运行 aigit run -- cargo test -p aigit-multi --lib notify::receive::tests::transport_receipts_precede_application 。测试用真实 Git 提交和实际读取函数，模拟四轮收件，阻止同步轮取件直到回执齐全。

**影响：** 当取件长时间跟不上收件，引用变化记录会积压，占用内存，处理新变化也可能等待。收件回执不能用来判定本机已采用。对象在 Git 里，队列中没有整份包体。

**已知原因：** notify/receive.rs 验包入队后立即回复，notify.rs 用 std::sync::mpsc::channel。每次最多只有一批在传，不能限制此前已确认、仍待处理的批数。见 formal/AigitFormal/Multi/Pipe.lean 中的 backlog 和 unbounded。
