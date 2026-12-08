//! Deterministic PRNG, seed parsing, and scenario definitions for randomized
//! kernel scenario testing. A single `u64` seed completely determines the
//! entire scenario (workdirs, operations, hook plan, and injected faults).
use std::collections::hash_map::RandomState;
use std::fmt::Write as _;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};

static SEED_COUNTER: AtomicU64 = AtomicU64::new(1);

/// SplitMix64 PRNG: fast, self-contained, and identical across platforms/builds.
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn range(&mut self, bound: usize) -> usize {
        debug_assert!(bound > 0);
        (self.next_u64() as usize) % bound
    }

    pub fn range_inclusive(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.range(hi - lo + 1)
    }

    pub fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    pub fn chance(&mut self, num: u32, den: u32) -> bool {
        (self.next_u64() % u64::from(den)) < u64::from(num)
    }

    pub fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range(items.len())]
    }
}

/// Generate a fresh OS-seeded random `u64` without external dependencies.
pub fn random_seed() -> u64 {
    let n = SEED_COUNTER.fetch_add(1, Ordering::Relaxed);
    RandomState::new().hash_one(n)
}

/// Parse `AIGIT_SIM_SEED` if set. Fails loudly on invalid values.
pub fn env_seed() -> Option<u64> {
    let raw = std::env::var("AIGIT_SIM_SEED").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u64::from_str_radix(hex, 16)
    } else {
        trimmed.parse::<u64>()
    };
    Some(parsed.unwrap_or_else(|e| panic!("invalid AIGIT_SIM_SEED={trimmed:?}: {e}")))
}

/// Parse `AIGIT_SIM_COUNT` if set. Fails loudly on invalid values.
pub fn env_count() -> Option<usize> {
    let raw = std::env::var("AIGIT_SIM_COUNT").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let n: usize = trimmed
        .parse()
        .unwrap_or_else(|e| panic!("invalid AIGIT_SIM_COUNT={trimmed:?}: {e}"));
    assert!(n > 0, "AIGIT_SIM_COUNT must be >= 1, got 0");
    Some(n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookDecision {
    Allow,
    Deny,
    PendingAllow,
    PendingDeny,
}

impl HookDecision {
    pub fn as_plan_line(self) -> &'static str {
        match self {
            HookDecision::Allow => "allow",
            HookDecision::Deny => "deny",
            HookDecision::PendingAllow => "pending_allow",
            HookDecision::PendingDeny => "pending_deny",
        }
    }
}

#[derive(Clone, Debug)]
pub enum HookPlan {
    None,
    Script(Vec<HookDecision>),
}

#[derive(Clone, Copy, Debug)]
pub enum EditTarget {
    /// Non-adjacent lines in `f.txt` (1/4/7/10) or occasionally adjacent (2/3).
    SharedLine(usize),
    /// Single-line `g.txt` (high conflict rate).
    SharedG,
    /// Workdir-private file `w{i}.txt` (clean merge).
    PrivateFile,
}

#[derive(Clone, Copy, Debug)]
pub enum CloseKind {
    Close,
    Abandon,
    RemoveWorktree,
}

#[derive(Clone, Copy, Debug)]
pub enum KernelFailpoint {
    AfterCandidate,
    BeforeLand,
    AfterLand,
    AfterMain,
    AfterVersion,
}

impl KernelFailpoint {
    pub fn name(self) -> &'static str {
        match self {
            KernelFailpoint::AfterCandidate => "after_candidate",
            KernelFailpoint::BeforeLand => "before_land",
            KernelFailpoint::AfterLand => "after_land",
            KernelFailpoint::AfterMain => "after_main",
            KernelFailpoint::AfterVersion => "after_version",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum WorkdirFailpoint {
    PublishFullIndex,
    PublishPathsIndex,
    MergeFiles,
    MergeIndex,
    MergeHead,
    RequestBeforeRecord,
}

impl WorkdirFailpoint {
    pub fn name(self) -> &'static str {
        match self {
            WorkdirFailpoint::PublishFullIndex => "publish_full_index",
            WorkdirFailpoint::PublishPathsIndex => "publish_paths_index",
            WorkdirFailpoint::MergeFiles => "merge_files",
            WorkdirFailpoint::MergeIndex => "merge_index",
            WorkdirFailpoint::MergeHead => "merge_head",
            WorkdirFailpoint::RequestBeforeRecord => "request_before_record",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PowerCut {
    LostNewestVersion,
    LostNewestChange,
    CutWorkStateFile,
    RemoveWorkStateFile,
    StaleSqliteMain,
    LostUnflushedEvents,
}

#[derive(Clone, Copy, Debug)]
pub enum PauseRace {
    ClaimReplace,
    ClaimCancel,
    MainReadLand,
    RequestCheckedDup,
    MergeWhileMainAdvances,
    SpreadWhileEnqueue,
    FollowWhileEnqueue,
}

#[derive(Clone, Copy, Debug)]
pub enum FaultPlan {
    KernelFp(KernelFailpoint),
    WorkdirFp(WorkdirFailpoint),
    Power(PowerCut),
    Pause {
        race: PauseRace,
        commit_before_merge: bool,
    },
}

#[derive(Clone, Debug)]
pub enum StepOp {
    Publish {
        wd: usize,
        target: EditTarget,
        commit_first: bool,
        by_path: bool,
    },
    Land {
        wd: usize,
        edit: Option<EditTarget>,
    },
    RunQueue,
    Cancel {
        pick: usize,
    },
    Retry {
        pick: usize,
    },
    Revert {
        pick: usize,
        by_change: bool,
    },
    Close {
        wd: usize,
        kind: CloseKind,
    },
    Sync {
        wd: usize,
    },
    PollEvents,
    RequestIdReplay {
        wd: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Scenario {
    pub seed: u64,
    pub workdirs: usize,
    pub follow: bool,
    pub hook: HookPlan,
    pub fault_at: usize,
    pub fault: FaultPlan,
    pub ops: Vec<StepOp>,
}

fn gen_edit_target(rng: &mut Rng) -> EditTarget {
    match rng.range(10) {
        0..=3 => {
            let line = *rng.choose(&[1usize, 4, 7, 10]);
            EditTarget::SharedLine(line)
        }
        4 => {
            let line = *rng.choose(&[2usize, 3]);
            EditTarget::SharedLine(line)
        }
        5..=6 => EditTarget::SharedG,
        _ => EditTarget::PrivateFile,
    }
}

fn gen_hook_plan(rng: &mut Rng) -> HookPlan {
    if rng.chance(1, 6) {
        return HookPlan::None;
    }
    let len = rng.range_inclusive(4, 8);
    let mut plan = Vec::with_capacity(len);
    for _ in 0..len {
        let decision = match rng.range(10) {
            0..=4 => HookDecision::Allow,
            5..=6 => HookDecision::Deny,
            7..=8 => HookDecision::PendingAllow,
            _ => HookDecision::PendingDeny,
        };
        plan.push(decision);
    }
    // Ensure at least one allow or pending_allow so scenarios actually land work.
    if !plan
        .iter()
        .any(|d| matches!(d, HookDecision::Allow | HookDecision::PendingAllow))
    {
        let idx = rng.range(len);
        plan[idx] = HookDecision::Allow;
    }
    HookPlan::Script(plan)
}

fn gen_fault_plan(seed: u64, rng: &mut Rng) -> FaultPlan {
    // `seed % 4` distributes consecutive seeds evenly across all 4 fault families
    // while keeping each individual seed completely self-contained.
    match seed % 4 {
        0 => FaultPlan::KernelFp(*rng.choose(&[
            KernelFailpoint::AfterCandidate,
            KernelFailpoint::BeforeLand,
            KernelFailpoint::AfterLand,
            KernelFailpoint::AfterMain,
            KernelFailpoint::AfterVersion,
        ])),
        1 => FaultPlan::WorkdirFp(*rng.choose(&[
            WorkdirFailpoint::PublishFullIndex,
            WorkdirFailpoint::PublishPathsIndex,
            WorkdirFailpoint::MergeFiles,
            WorkdirFailpoint::MergeIndex,
            WorkdirFailpoint::MergeHead,
            WorkdirFailpoint::RequestBeforeRecord,
        ])),
        2 => FaultPlan::Power(*rng.choose(&[
            PowerCut::LostNewestVersion,
            PowerCut::LostNewestChange,
            PowerCut::CutWorkStateFile,
            PowerCut::RemoveWorkStateFile,
            PowerCut::StaleSqliteMain,
            PowerCut::LostUnflushedEvents,
        ])),
        _ => FaultPlan::Pause {
            race: *rng.choose(&[
                PauseRace::ClaimReplace,
                PauseRace::ClaimCancel,
                PauseRace::MainReadLand,
                PauseRace::RequestCheckedDup,
                PauseRace::MergeWhileMainAdvances,
                PauseRace::SpreadWhileEnqueue,
                PauseRace::FollowWhileEnqueue,
            ]),
            commit_before_merge: rng.bool(),
        },
    }
}

fn gen_op(rng: &mut Rng, workdirs: usize) -> StepOp {
    let wd = rng.range(workdirs);
    match rng.range(20) {
        0..=4 => StepOp::Publish {
            wd,
            target: gen_edit_target(rng),
            commit_first: rng.chance(1, 4),
            by_path: rng.chance(1, 3),
        },
        5..=9 => StepOp::Land {
            wd,
            edit: rng.chance(3, 4).then(|| gen_edit_target(rng)),
        },
        10..=11 => StepOp::RunQueue,
        12 => StepOp::Cancel { pick: rng.range(8) },
        13 => StepOp::Retry { pick: rng.range(8) },
        14 => StepOp::Revert {
            pick: rng.range(8),
            by_change: rng.bool(),
        },
        15 => StepOp::Close {
            wd,
            kind: *rng.choose(&[
                CloseKind::Close,
                CloseKind::Abandon,
                CloseKind::RemoveWorktree,
            ]),
        },
        16..=17 => StepOp::Sync { wd },
        18 => StepOp::PollEvents,
        _ => StepOp::RequestIdReplay { wd },
    }
}

impl Scenario {
    pub fn generate(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let workdirs = rng.range_inclusive(2, 4);
        let fault = gen_fault_plan(seed, &mut rng);
        // Certain faults require `aigit.follow` to be true or false so the target
        // code path is guaranteed to execute rather than being silently bypassed.
        let follow = match fault {
            FaultPlan::Pause {
                race: PauseRace::SpreadWhileEnqueue | PauseRace::FollowWhileEnqueue,
                ..
            } => true,
            FaultPlan::WorkdirFp(
                WorkdirFailpoint::MergeFiles
                | WorkdirFailpoint::MergeIndex
                | WorkdirFailpoint::MergeHead,
            )
            | FaultPlan::Pause {
                race: PauseRace::MergeWhileMainAdvances,
                ..
            } => false,
            _ => rng.bool(),
        };
        let hook = gen_hook_plan(&mut rng);
        let op_count = rng.range_inclusive(8, 14);
        let mut ops = Vec::with_capacity(op_count);
        for _ in 0..op_count {
            ops.push(gen_op(&mut rng, workdirs));
        }
        let fault_at = rng.range_inclusive(2, op_count.saturating_sub(2).max(2));
        Self {
            seed,
            workdirs,
            follow,
            hook,
            fault_at,
            fault,
            ops,
        }
    }

    pub fn describe(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "seed: {}", self.seed);
        let _ = writeln!(
            out,
            "replay: AIGIT_SIM_SEED={} cargo test --test sim -- --nocapture",
            self.seed
        );
        let _ = writeln!(
            out,
            "config: workdirs={}, follow={}, hook={:?}, fault_at={}, fault={:?}",
            self.workdirs, self.follow, self.hook, self.fault_at, self.fault
        );
        for (idx, op) in self.ops.iter().enumerate() {
            let marker = if idx == self.fault_at { " [FAULT]" } else { "" };
            let _ = writeln!(out, "  step {idx:02}{marker}: {op:?}");
        }
        out
    }
}
