namespace DaemonReuse

-- 目录和对象库取文件身份，中心和程序换版时也要重开。重启时整张表丢弃。
structure Binding where
  common : Nat
  directory : Nat
  objects : Nat
  center : Nat
  executable : Nat
  deriving DecidableEq

structure Session where
  binding : Binding
  finished : Bool
  deriving DecidableEq

abbrev Pool := Nat → Option Session

def reusable (pool : Pool) (current : Binding) : Bool :=
  decide (pool current.common = some ⟨current, true⟩)

def finish (pool : Pool) (current : Binding) (success : Bool) : Pool :=
  fun key => if key = current.common then
    (if success then some ⟨current, true⟩ else none)
  else pool key

theorem isolated (pool : Pool) (a b : Binding) (ok : Bool)
    (different : b.common ≠ a.common) :
    reusable (finish pool a ok) b = reusable pool b := by
  simp [reusable, finish, different]

theorem invalidated (pool : Pool) (old current : Binding)
    (same : current.common = old.common) (changed : current ≠ old) :
    reusable (finish pool old true) current = false := by
  simp [reusable, finish, same, Ne.symm changed]

theorem discarded (pool : Pool) (a : Binding) :
    reusable (finish pool a false) a = false := by simp [reusable, finish]

theorem restarted (a : Binding) : reusable (fun _ => none) a = false := by
  simp [reusable]

-- 只保留已读到的完整对象号。引用每轮重新解析，缺失项下轮仍查。
abbrev Objects := Nat → Option Nat
def read (cache live : Objects) (id : Nat) := (cache id).orElse (fun _ => live id)

theorem sameAnswer (cache live : Objects) (tip : Nat)
    (stable : ∀ id value, cache id = some value → live id = some value) :
    read cache live tip = live tip := by
  unfold read
  cases h : cache tip with
  | none => rfl
  | some v => exact (stable tip v h).symm

-- 普通流和收尾后回答的流只交换发回回答与收尾的顺序。
inductive Action where
  | finish | reply | plugin
  deriving DecidableEq

def steps (afterFinish : Bool) : List Action :=
  if afterFinish then [.finish, .reply, .plugin] else [.reply, .plugin, .finish]

def ordered (actions : List Action) : Bool :=
  decide (actions.idxOf .finish < actions.idxOf .plugin)

theorem ordered_reply : ordered (steps true) = true := by decide
theorem early_reply_can_race : ordered (steps false) = false := by decide

-- 一轮开始只取走自己目录的会话。其余目录即使先后交错完成也各自独立。
theorem commute (pool : Pool) (a b : Binding) (x y : Bool)
    (different : a.common ≠ b.common) :
    finish (finish pool a x) b y = finish (finish pool b y) a x := by
  funext key
  by_cases ha : key = a.common
  · subst key
    simp [finish, different]
  · simp [finish, ha]

end DaemonReuse
