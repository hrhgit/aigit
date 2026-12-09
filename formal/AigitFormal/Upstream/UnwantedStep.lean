import AigitFormal.Upstream.Withdraw
import AigitFormal.Upstream.TabStep

/-!
# What one step does, for `no_unwanted_landing`

Frame facts `Unwanted.lean` reads instead of the step: who an entry's requester was before
(`track_step`: the same request on an entry with fewer withdrawals and in line if it is now, or
a request put in line by this step, `Src`); `withdrawn_requests` and the sessions only grow;
a write on its way is an old one, or a new `enqueue` of a waiting entry with no denial, or a
`client_alarms`.
-/

set_option linter.unusedSimpArgs false

namespace Upstream

/-- The server's premises of `no_unwanted_landing`: the code after upfence (`withdrawn_requests`,
the write lock, phase B reading denials, `asked` by every request id), `serve` not killed
between the check and the write, `server.db` kept. -/
structure Fenced (cfg : Cfg) : Prop where
  first : cfg.firstOnly = false
  fence : cfg.noFence = false
  lock  : cfg.noLock = false
  den   : cfg.resendDenied = false
  kill  : cfg.kill = false
  loss  : cfg.srvLoss = false
  sess  : cfg.noSession = false

/-! ## Field lemmas of the client's helpers -/

section helpers
variable (cfg : Cfg) (s : St) (m e : Nat)

@[simp] theorem cancelSrv_fly (reach got : Bool) : (cancelSrv cfg s m e reach got).1.fly = s.fly := by
  obtain ⟨_, _, _, _, _, _, h, -⟩ := cancelSrv_shape cfg s m e reach got; rw [h]

@[simp] theorem cancelAsk_fly (reach got : Bool) : (cancelAsk cfg s m e reach got).1.fly = s.fly := by
  obtain ⟨_, _, _, _, _, _, h, -⟩ := cancelAsk_shape cfg s m e reach got; rw [h]

@[simp] theorem cancelA_fly (y : SEnt) (got : Bool) : (cancelA cfg s m e y got).fly = s.fly := by
  obtain ⟨_, _, _, _, _, h, -⟩ := cancelA_shape cfg s m e y got; rw [h]

@[simp] theorem cancelA_ep (y : SEnt) (got : Bool) : (cancelA cfg s m e y got).ep = s.ep := by
  obtain ⟨_, _, _, _, _, h, -⟩ := cancelA_shape cfg s m e y got; rw [h]

@[simp] theorem cancelA_wdn (y : SEnt) (got : Bool) : (cancelA cfg s m e y got).wdn = s.wdn := by
  obtain ⟨_, _, _, _, _, h, -⟩ := cancelA_shape cfg s m e y got; rw [h]

theorem cancelW_sup {x : Rid} (r : Rid) (h : x ∈ s.wdn) : x ∈ cancelW cfg s r := by
  unfold cancelW; split
  · exact List.mem_append_left _ h
  · exact h

theorem bump_ge (x : Nat) : s.ep x ≤ bump s m x := by
  unfold bump; rw [upd_apply]; split
  · subst_vars; omega
  · exact Nat.le_refl _

theorem cancelSrv_ep (reach got : Bool) (x : Nat) : s.ep x ≤ (cancelSrv cfg s m e reach got).1.ep x := by
  unfold cancelSrv; repeat' split
  all_goals first | exact Nat.le_refl _ | exact bump_ge s m x

theorem cancelSrv_wdn (reach got : Bool) {x : Rid} (h : x ∈ s.wdn) :
    x ∈ (cancelSrv cfg s m e reach got).1.wdn := by
  unfold cancelSrv; repeat' split
  all_goals first | exact h | exact cancelW_sup cfg s _ h

theorem cancelAsk_ep (reach got : Bool) (x : Nat) : s.ep x ≤ (cancelAsk cfg s m e reach got).1.ep x := by
  unfold cancelAsk; repeat' split
  all_goals first | exact Nat.le_refl _ | exact cancelSrv_ep cfg s m e reach got x

theorem cancelAsk_wdn (reach got : Bool) {x : Rid} (h : x ∈ s.wdn) :
    x ∈ (cancelAsk cfg s m e reach got).1.wdn := by
  unfold cancelAsk; repeat' split
  all_goals first | exact h | exact cancelSrv_wdn cfg s m e reach got h

end helpers

/-! ## Who asked, before the step -/

/-- A requester of an entry after a step was a requester of the same entry before, which was in
line if this one is and had no more withdrawals; or this step put it in line (`Src`). -/
theorem track_step (cfg : Cfg) (s : St) (a : Act) {z : SEnt} (hz : z ∈ (step cfg s a).tab)
    {r : Rid} (hr : r ∈ z.who) :
    (∃ y ∈ s.tab, r ∈ y.who ∧ (z.st.inLine = true → y.st.inLine = true) ∧ (∀ x ∈ y.wd, x ∈ z.wd) ∧
      (y.st.inLine = false → z.st = y.st)) ∨
      Src cfg s a r := by
  rcases tab_stepP cfg s a with h | ⟨f, ⟨-, -, h3, h4, h5⟩, h⟩ | ⟨r', ch, v, hP, h⟩ <;> rw [h] at hz
  · exact Or.inl ⟨z, hz, hr, id, fun x hx => hx, fun _ => rfl⟩
  · obtain ⟨y, hy, rfl⟩ := List.mem_map.1 hz
    refine Or.inl ⟨y, hy, by rw [h4] at hr; exact hr, fun hl => ?_, h5 y, h3 y⟩
    cases hy' : y.st.inLine
    · rw [h3 y hy', hy'] at hl; cases hl
    · rfl
  · rcases enq_spec s.tab r' ch v with ⟨y, -, -, -, -, he⟩ | ⟨y, -, -, -, -, he⟩ | he <;>
      rw [he] at hz
    · change z ∈ s.tab.map (whoF y.rid r') at hz
      obtain ⟨y0, hy0, rfl⟩ := List.mem_map.1 hz
      by_cases hrr : r = r'
      · subst hrr; exact Or.inr hP
      · left; refine ⟨y0, hy0, ?_, ?_, ?_, ?_⟩
        · unfold whoF at hr; split at hr
          · simp only [List.mem_append, List.mem_singleton] at hr
            exact hr.resolve_right hrr
          · exact hr
        · unfold whoF; split <;> exact id
        · unfold whoF; split <;> exact fun x hx => hx
        · unfold whoF; split <;> exact fun _ => rfl
    · exact Or.inl ⟨z, hz, hr, id, fun x hx => hx, fun _ => rfl⟩
    · change z ∈ s.tab.map (goneF ch) ++ _ at hz
      simp only [List.mem_append, List.mem_singleton] at hz
      rcases hz with hz | rfl
      · obtain ⟨y0, hy0, rfl⟩ := List.mem_map.1 hz
        refine Or.inl ⟨y0, hy0, ?_, ?_, ?_, ?_⟩
        · unfold goneF at hr; split at hr <;> exact hr
        · unfold goneF; split
          · intro h'; simp [SSt.inLine] at h'
          · exact id
        · unfold goneF; split <;> exact fun x hx => hx
        · unfold goneF; split
          · next hc => intro hl; rw [hc.2] at hl; cases hl
          · exact fun _ => rfl
      · simp at hr; subst hr; exact Or.inr hP

/-! ## What only grows -/

theorem wdn_step (cfg : Cfg) (s : St) (a : Act) {x : Rid} (h : x ∈ s.wdn) :
    x ∈ (step cfg s a).wdn := by
  cases a with
  | askCancel m e reach got => exact cancelAsk_wdn cfg s m e reach got h
  | askRace m e got =>
    simp only [step]; split
    · split
      · exact cancelSrv_wdn cfg s m e true got h
      · exact h
    · exact h
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · have h1 := cancelAsk_wdn cfg s m e reach got h
        split
        · next s1 hs1 => rw [hs1] at h1; exact h1
        · next s1 hs1 => rw [hs1] at h1; exact h1
      · exact h
    · exact h
  | phA m e got =>
    simp only [step]; (repeat' split) <;>
      first
      | exact h
      | (simp only [cancelA_wdn]; exact h)
      | (simp only [endL_wdn]; exact cancelW_sup cfg s _ h)
      | exact cancelW_sup cfg s _ h
      | (simp only [endL_wdn]; exact h)
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact h
      | (simp only [endL_wdn]; exact h)
      | (simp only [commitF_wdn]; exact h)

theorem ep_step {cfg : Cfg} (hl : cfg.srvLoss = false) (s : St) (a : Act) (x : Nat) :
    s.ep x ≤ (step cfg s a).ep x := by
  cases a with
  | askCancel m e reach got => exact cancelAsk_ep cfg s m e reach got x
  | askRace m e got =>
    simp only [step]; split
    · split
      · exact cancelSrv_ep cfg s m e true got x
      · exact Nat.le_refl _
    · exact Nat.le_refl _
  | replace m e v reach got =>
    simp only [step]; split
    · split
      · have h1 := cancelAsk_ep cfg s m e reach got x
        split
        · next s1 hs1 => rw [hs1] at h1; exact h1
        · next s1 hs1 => rw [hs1] at h1; exact h1
      · exact Nat.le_refl _
    · exact Nat.le_refl _
  | srvLoss => simp [step, hl]
  | _ =>
    simp only [step]; (repeat' split) <;>
      first
      | exact Nat.le_refl _
      | exact bump_ge s _ x
      | (simp only [endL_ep]; exact bump_ge s _ x)
      | (simp only [endL_ep]; exact Nat.le_refl _)
      | (simp only [commitF_ep]; exact Nat.le_refl _)
      | (simp only [cancelA_ep]; exact Nat.le_refl _)

/-- A write on its way after a step: one that was on its way, or the late send of a waiting
entry with no denial, in the current session, or a `client_alarms`. -/
def NewFly (cfg : Cfg) (s : St) (a : Act) (f : Fly) : Prop :=
  (∃ m e l, a = .sendLate m e ∧ f = ⟨m, s.ep m, false, .enq ⟨m, e⟩ l.ch l.v⟩ ∧
    s.lq m e = some l ∧ l.st = .waiting ∧ (cfg.resendDenied = true ∨ s.den m e = none)) ∨
  (∃ m on, a = .reportAlarms m ∧ f = ⟨m, s.ep m, false, .alarms on⟩)

theorem eraseIdx_sub {l : List Fly} {k : Nat} {f : Fly} (h : f ∈ l.eraseIdx k) : f ∈ l :=
  List.mem_of_mem_eraseIdx h

theorem fly_step {cfg : Cfg} (hL : cfg.noLock = false) (hK : cfg.kill = false) (s : St) (a : Act)
    {f : Fly} (hf : f ∈ (step cfg s a).fly) : f ∈ s.fly ∨ NewFly cfg s a f := by
  cases a with
  | checkFly k =>
    simp only [step, hL] at hf; (repeat' split at hf) <;>
      first
      | exact Or.inl hf
      | exact Or.inl (eraseIdx_sub hf)
      | (simp only [commitF] at hf; (repeat' split at hf) <;> exact Or.inl (eraseIdx_sub hf))
      | contradiction
  | commitFly k =>
    simp only [step] at hf; (repeat' split at hf) <;>
      first
      | exact Or.inl hf
      | (simp only [commitF] at hf; (repeat' split at hf) <;> exact Or.inl (eraseIdx_sub hf))
  | killServe k =>
    simp only [step, hK] at hf; (repeat' split at hf) <;> first | exact Or.inl hf | simp_all
  | sendLate m e =>
    simp only [step] at hf; split at hf
    · next l hl =>
      split at hf
      · next hc =>
        simp only [List.mem_append, List.mem_singleton] at hf
        rcases hf with hf | rfl
        · exact Or.inl hf
        · exact Or.inr (Or.inl ⟨m, e, l, rfl, rfl, hl, hc.1, hc.2.2.2.2.2⟩)
      · exact Or.inl hf
    · exact Or.inl hf
  | reportAlarms m =>
    simp only [step, List.mem_append, List.mem_singleton] at hf
    rcases hf with hf | rfl
    · exact Or.inl hf
    · exact Or.inr (Or.inr ⟨m, _, rfl, rfl⟩)
  | askCancel m e reach got => simp only [step, cancelAsk_fly] at hf; exact Or.inl hf
  | askRace m e got =>
    simp only [step] at hf; (repeat' split at hf) <;>
      first | exact Or.inl hf | (simp only [cancelSrv_fly] at hf; exact Or.inl hf)
  | replace m e v reach got =>
    simp only [step] at hf; split at hf
    · split at hf
      · split at hf
        · next s1 hs1 =>
          have h1 := cancelAsk_fly cfg s m e reach got; rw [hs1] at h1
          exact Or.inl (h1 ▸ hf)
        · next s1 hs1 =>
          have h1 := cancelAsk_fly cfg s m e reach got; rw [hs1] at h1
          exact Or.inl (h1 ▸ hf)
      · exact Or.inl hf
    · exact Or.inl hf
  | _ =>
    simp only [step] at hf; (repeat' split at hf) <;>
      first
      | exact Or.inl hf
      | (simp only [endL_fly] at hf; exact Or.inl hf)
      | (simp only [cancelA_fly] at hf; exact Or.inl hf)

end Upstream
