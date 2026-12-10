import AigitFormal.QueueV3.InvScan

/-!
# QueueV3 `pass`, `passCrash`, and `reconcile` invariants and key identities

Proves `pass_inv`, `pass_of_quiescent`, `pass_idemp`, `passCrash_inv`, `reconcile_passCrash`
(reconciling after any crash during `pass` yields the exact same state as a normal `pass`),
`reconcile_inv`, and `reconcile_idemp`.
-/

namespace QueueV3

theorem passFuel_inv (mf : MergeFn) :
    ∀ (fuel : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      Inv (passFuel mf fuel s) ∧ Quiescent (passFuel mf fuel s)
  | 0, _, _, _, hlt => by omega
  | fuel + 1, s, hinv, href, hlt => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    simp only [passFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan
      exact ⟨hscan.1, hscan.2.1⟩
    | landed sCr cand =>
      rw [hres] at hscan
      obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      exact passFuel_inv mf fuel (applyCommitToDb sCr cand) hinv' href' (by omega)

theorem passFuel_eq_of_gt (mf : MergeFn) :
    ∀ (f1 f2 : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < f1 → s.wanted.length < f2 →
      passFuel mf f1 s = passFuel mf f2 s
  | 0, _, _, _, _, h1, _ => by omega
  | _, 0, _, _, _, _, h2 => by omega
  | f1 + 1, f2 + 1, s, hinv, href, h1, h2 => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    simp only [passFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' => rfl
    | landed sCr cand =>
      rw [hres] at hscan
      obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      exact passFuel_eq_of_gt mf f1 f2 (applyCommitToDb sCr cand) hinv' href' (by omega) (by omega)

theorem pass_inv (mf : MergeFn) {s : State} (hinv : Inv s) (href : s.refChain = s.dbChain) :
    Inv (pass mf s) ∧ Quiescent (pass mf s) :=
  passFuel_inv mf (s.wanted.length + 1) s hinv href (Nat.lt_succ_self _)

private theorem passScan_of_quiescent (mf : MergeFn) :
    ∀ (rem keptRev : List Entry) (s : State),
      (∀ e ∈ rem, QuiescentEntry s e) →
      passScan mf s keptRev rem = .done { s with wanted := keptRev.reverse ++ rem }
  | [], keptRev, s, _ => by simp [passScan]
  | e :: rest, keptRev, s, hq => by
    obtain ⟨⟨c, hc⟩, hff, hap⟩ := hq e (by simp)
    have hens : ensureCand mf s e = .ready e s.verdicts := by
      simp [ensureCand, hc]
    simp only [passScan, hens, hff, hap, Bool.false_eq_true, ite_false]
    rw [passScan_of_quiescent mf rest (e :: keptRev) s (fun x hx => hq x (by simp [hx]))]
    simp [List.reverse_cons, List.append_assoc]

theorem pass_of_quiescent (mf : MergeFn) {s : State} (hq : Quiescent s) :
    pass mf s = s := by
  unfold pass
  simp only [passFuel, passScan_of_quiescent mf s.wanted [] s hq.2, List.reverse_nil, List.nil_append]

theorem pass_idemp (mf : MergeFn) {s : State} (hinv : Inv s) (href : s.refChain = s.dbChain) :
    pass mf (pass mf s) = pass mf s :=
  pass_of_quiescent mf (pass_inv mf hinv href).2

theorem passCrashFuel_inv (mf : MergeFn) :
    ∀ (fuel idx : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      Inv (passCrashFuel mf fuel idx s)
  | 0, _, _, _, _, hlt => by omega
  | fuel + 1, idx, s, hinv, href, hlt => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    simp only [passCrashFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' => rw [hres] at hscan; exact hscan.1
    | landed sCr cand =>
      rw [hres] at hscan
      obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
      cases idx with
      | zero => exact hcr_inv
      | succ k =>
        obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
        have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
        simp at hlen
        exact passCrashFuel_inv mf fuel k (applyCommitToDb sCr cand) hinv' href' (by omega)

theorem passCrash_inv (mf : MergeFn) (idx : Nat) {s : State} (hinv : Inv s)
    (href : s.refChain = s.dbChain) : Inv (passCrash mf idx s) :=
  passCrashFuel_inv mf (s.wanted.length + 1) idx s hinv href (Nat.lt_succ_self _)

/-- Reconciling a crashed `passCrash` produces the exact same state as a normal `pass`. -/
theorem reconcile_passCrashFuel (mf : MergeFn) :
    ∀ (fuel idx : Nat) (s : State),
      Inv s → s.refChain = s.dbChain → s.wanted.length < fuel →
      reconcile mf (passCrashFuel mf fuel idx s) = passFuel mf fuel s
  | 0, _, _, _, _, hlt => by omega
  | fuel + 1, idx, s, hinv, href, hlt => by
    have hsc : ScanInv s [] s.wanted := ⟨hinv, href, by simp⟩
    have hscan := passScan_inv mf s.wanted [] s hsc
    simp only [passCrashFuel, passFuel]
    cases hres : passScan mf s [] s.wanted with
    | done s' =>
      rw [hres] at hscan
      exact reconcile_eq_of_eq mf hscan.2.1.1
    | landed sCr cand =>
      rw [hres] at hscan
      obtain ⟨hcr_inv, hcr_ref, hisC, _, _, _, _, _, hlen⟩ := hscan
      obtain ⟨hinv', href'⟩ := hcr_inv.applyCommitToDb_cons hcr_ref
      have hlen' := applyCommitToDb_wanted_lt hcr_inv hcr_ref hisC
      simp at hlen
      cases idx with
      | zero =>
        rw [reconcile_cons mf hcr_ref]
        exact passFuel_eq_of_gt mf _ fuel (applyCommitToDb sCr cand) hinv' href'
          (Nat.lt_succ_self _) (by omega)
      | succ k =>
        exact reconcile_passCrashFuel mf fuel k (applyCommitToDb sCr cand) hinv' href' (by omega)

theorem reconcile_passCrash (mf : MergeFn) (idx : Nat) {s : State}
    (hinv : Inv s) (href : s.refChain = s.dbChain) :
    reconcile mf (passCrash mf idx s) = pass mf s :=
  reconcile_passCrashFuel mf (s.wanted.length + 1) idx s hinv href (Nat.lt_succ_self _)

theorem reconcile_inv (mf : MergeFn) {s : State} (hinv : Inv s) :
    Inv (reconcile mf s) ∧ (reconcile mf s).refChain = (reconcile mf s).dbChain := by
  rcases hinv.ref_eq_or_cons with heq | ⟨c, hcons⟩
  · rw [reconcile_eq_of_eq mf heq]; exact ⟨hinv, heq⟩
  · rw [reconcile_cons mf hcons]
    obtain ⟨hinv', href'⟩ := hinv.applyCommitToDb_cons hcons
    obtain ⟨hinv'', hq''⟩ := pass_inv mf hinv' href'
    exact ⟨hinv'', hq''.1⟩

theorem reconcile_idemp (mf : MergeFn) {s : State} (hinv : Inv s) :
    reconcile mf (reconcile mf s) = reconcile mf s :=
  reconcile_eq_of_eq mf (reconcile_inv mf hinv).2

end QueueV3
