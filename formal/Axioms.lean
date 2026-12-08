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
#print axioms Upstream.landings_only_by_land
#print axioms Upstream.landed_by_server
#print axioms Upstream.local_main_landings
#print axioms Upstream.local_main_ff
#print axioms Upstream.mail_at_most_once
#print axioms Upstream.mail_exactly_once
#print axioms Upstream.mail_stays_once
#print axioms Upstream.enqueued_once
#print axioms Upstream.lands_once
#print axioms Upstream.request_kept
#print axioms Upstream.request_reaches
#print axioms Upstream.run_rids_mono
#print axioms Upstream.mail_twice_without_atomic
#print axioms Upstream.queued_twice_if_ids_expire
#print axioms QueueV2.eventually_leaves
#print axioms QueueV2.stuck_without_reask
