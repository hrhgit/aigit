import AigitFormal

-- Minimum observations per durable wait, including packed refs
#print axioms EventWait.lower
#print axioms EventWait.exact_reads
#print axioms EventWait.optimal
#print axioms EventWait.row_witness
#print axioms EventWait.reuse_empty
#print axioms EventWait.requested_cursor_is_insufficient
#print axioms EventWait.temporary_shadow
#print axioms EventWait.timed
-- Ordered crosscheck history and disk fingerprint observations
#print axioms CrosscheckFloor.ordered_window
#print axioms CrosscheckFloor.attained
#print axioms CrosscheckFloor.unchanged
#print axioms CrosscheckFloor.required
#print axioms CrosscheckFloor.least
#print axioms Attribution.ordered_hits
#print axioms Attribution.known_self
#print axioms Attribution.correct
#print axioms Attribution.reused
#print axioms Attribution.least
#print axioms Attribution.public_least
#print axioms DiskFloor.necessary
#print axioms DiskFloor.attained
#print axioms DiskFloor.least_lookups
#print axioms DiskFloor.same_fingerprint
