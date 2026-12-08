import AigitFormal.Upstream.Model

/-!
# What breaks without the premises

Two concrete runs, checked by evaluation (`decide`).

* `mail_twice_without_atomic`: if running a mail and recording its number are two steps, a
  duplicated message and a crash between the two steps run the mail twice.
* `queued_twice_if_ids_expire`: if the server forgets a request id (the core keeps them 7
  days) while the machine still resends the request (it is offline, or has not seen the
  result), the request is queued twice.
-/

namespace Upstream

theorem mail_twice_without_atomic :
    ((run ⟨false, true⟩ St.init
      [.post 0 0, .sendMail 0 0, .dupDown (.mail 0 0), .recvDown (.mail 0 0), .crash 0,
       .recvDown (.mail 0 0)]).execd 0).count 0 = 2 := by
  decide

theorem queued_twice_if_ids_expire :
    ((run ⟨true, false⟩ St.init
      [.request 0 0 5, .sendEnq 0 0, .recvUp (.enq ⟨0, 0⟩ 5), .expire ⟨0, 0⟩, .sendEnq 0 0,
       .recvUp (.enq ⟨0, 0⟩ 5)]).enqLog).count ⟨0, 0⟩ = 2 := by
  decide

end Upstream
