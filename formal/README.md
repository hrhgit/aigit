# 形式化模型

用 Lean 4（`leanprover/lean4:v4.36.0`，见 `lean-toolchain`）写的参考模型。单独检查，不进 `cargo test`（要装 Lean）：

```
cd formal && ./check.sh
```

`check.sh` 先 `lake build`，再用 `Axioms.lean` 列出各条主要定理用到的公理，有 `sorryAx` 就失败，最后核对 `queue-golden.jsonl` 和模型生成的一样。`.lake/` 是构建产物，不进仓库。

## 旧版的（对的是旧版服务器）

这几份从旧版的 `aformal` 原样搬来，对的是旧版服务器（`crates/aigit-server`，现在已经没有了），新内核不能直接用：

- `AigitFormal/Queue.lean`：旧队列的活性 `Queue.eventually_leaves`。按队列顺序验证；有待落地提交时队列不前进；环境超时放回队尾，次数有限；落地恢复连续失败到上限时通知负责人。排着的改动在有限步内离开队列，或者负责人收到通知。
- `AigitFormal/QueueTrace.lean`、`QueueGolden.lean`、`queue-golden.jsonl`：给旧队列带上号，生成对照文件。旧服务器的测试重放它；现在仓库里没有重放它的测试了，`check.sh` 只核对文件和模型一致。
- `AigitFormal/Order.lean`：冲突时“谁迁就谁”的次序不成环（`Order.no_cycle`、`Order.someone_free`）。新内核没有这条次序，留着备用。
- `AigitFormal/Parallel.lean`：并行预先验证时，落地的一定是验过的那棵树（`Parallel.safe` 等）。等“一次验证多个候选”要做时再用。
