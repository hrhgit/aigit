-- Axioms the main results rest on; check.sh fails if any of them needs `sorryAx`.
import AigitFormal
#print axioms Queue.eventually_leaves
#print axioms QueueTrace.stepL_erase
#print axioms Order.no_cycle
#print axioms Order.someone_free
#print axioms Parallel.safe
#print axioms Parallel.queued_change_leaves
#print axioms Parallel.stuck_without_guard
#print axioms Parallel.unsafe_without_base_check
