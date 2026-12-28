use super::{Check, Observation, Repair, directory};
use crate::Result;
use crate::bisect::{EvalCtx, ItemProbe, UnitProbe, merge_detached};
use crate::config::{Config, TestUnit};
use crate::git::{Repo, trailers};
use crate::item::Item;
use crate::state::StateDb;
use std::collections::BTreeSet;

pub(super) use crate::item::Verdict;

const REPEATS: usize = 5;

pub(super) fn can_repeat(config: &Config, block: &str, item: &Item) -> bool {
    match item {
        Item::Test { .. } => config
            .units()
            .into_iter()
            .any(|u| u.key == block && u.rerun.is_some()),
        Item::Block => config.has_unit_key(block),
        Item::Compile { .. } => false,
    }
}

pub(super) struct Probes {
    repo: Repo,
    db: StateDb,
    config: Config,
    units: Vec<TestUnit>,
    compile_units: Vec<TestUnit>,
}

impl Probes {
    pub(super) fn new(repo: &Repo, mut config: Config) -> Result<Self> {
        let mut repo = repo.clone();
        repo.state_dir = directory(&repo);
        let db = StateDb::open(&repo.state_dir)?;
        crate::worker::cleanup_stale_running(&db, &repo)?;
        config.dir = repo.state_dir.join("work");
        config.read_set = false;
        let units = config.units();
        let (_, compile_units) = crate::fast::configured(&repo, config.clone())?;
        Ok(Self {
            repo,
            db,
            config,
            units,
            compile_units,
        })
    }

    pub(super) fn observe(&mut self, job: &mut Repair, main: &str) -> Result<Verdict> {
        if let Some(obs) = &job.checked
            && obs.main == main
            && obs.definition == self.config.fingerprint
            && (obs.verdict != Verdict::Unknown || job.flaky && job.address.is_none())
        {
            return Ok(obs.verdict);
        }
        let verdict = self.judge(job, main, false)?;
        job.checked = Some(Observation {
            main: main.into(),
            definition: self.config.fingerprint.clone(),
            verdict,
        });
        Ok(verdict)
    }

    pub(super) fn judge(&mut self, job: &Repair, commit: &str, candidate: bool) -> Result<Verdict> {
        let mut consensus = Verdict::Good;
        for check in &job.checks {
            let repeats = if job.flaky { REPEATS } else { 1 };
            let (mut passed, mut failed) = (0, 0);
            for _ in 0..repeats {
                match self.run(check, commit, job.flaky, job.deadline)? {
                    Verdict::Good => passed += 1,
                    Verdict::Bad => failed += 1,
                    Verdict::Unknown => {}
                }
            }
            if failed > 0 && (!job.flaky || passed > 0 || candidate || job.address.is_some()) {
                return Ok(Verdict::Bad);
            }
            if passed != repeats {
                consensus = Verdict::Unknown;
            }
        }
        Ok(consensus)
    }

    fn run(
        &self,
        check: &Check,
        commit: &str,
        repeat: bool,
        deadline: Option<i64>,
    ) -> Result<Verdict> {
        let mut config = self.config.clone();
        if let Some(end) = deadline {
            let left = end - crate::now();
            if left <= 0 {
                return Ok(Verdict::Unknown);
            }
            config.timeout_secs = config.timeout_secs.min(left as u64);
        }
        if repeat && !can_repeat(&config, &check.block, &check.item) {
            return Ok(Verdict::Unknown);
        }
        let unit = |units: &'_ [TestUnit]| units.iter().position(|u| u.key == check.block);
        let compile = check
            .item
            .is_compile()
            .then(|| unit(&self.compile_units))
            .flatten();
        let unit = compile
            .map(|i| &self.compile_units[i])
            .or_else(|| unit(&self.units).map(|i| &self.units[i]));
        let Some(unit) = unit else {
            return Ok(Verdict::Unknown);
        };
        let mut ctx = EvalCtx::new(&self.repo, &self.db, &config, commit);
        if compile.is_some() {
            // Use the fast command in this checkout. Do not acquire the
            // background fast worker's lock while preparing a landing verdict.
            ctx.fast_environment = Some(config.fingerprint.clone());
        }
        let mut probe = UnitProbe {
            ctx: &mut ctx,
            unit,
        };
        let out = probe.eval(&check.item, commit, "repairing", false);
        self.db.clear_finished()?;
        out.map(|out| out.verdict)
    }

    /// Try B's actual landing diff against the context both with and without
    /// A. This also works when B's version already included A in its base.
    pub(super) fn interaction(&self, job: &Repair) -> Result<Option<String>> {
        let repo = &self.repo;
        let late = &job.origin;
        let late_msg = repo.commit_message(late)?;
        let Some(version) = trailers(&late_msg, "Aigit-Version").pop() else {
            return Ok(None);
        };
        let Some(parent) = repo.commit(&format!("{late}^1"))? else {
            return Ok(None);
        };
        let mut earlier = vec![parent.clone()];
        if let Some(base) = repo.commit(&format!("{version}^1"))?
            && let Some(chain) = repo.first_parent_chain(&base, &parent)?
        {
            earlier.extend(chain.into_iter().rev().skip(1));
        }
        let mut seen = BTreeSet::new();
        for early in earlier.into_iter().filter(|c| seen.insert(c.clone())) {
            if trailers(&repo.commit_message(&early)?, "Aigit-Version").is_empty() {
                continue;
            }
            let Some(base) = repo.commit(&format!("{early}^1"))? else {
                continue;
            };
            let Some(late_alone) = transfer(repo, &parent, late, &base)? else {
                continue;
            };
            let together = if early == parent {
                Some(late.clone())
            } else {
                transfer(repo, &parent, late, &early)?
            };
            let Some(together) = together else {
                continue;
            };
            for check in &job.checks {
                if self.run(check, &late_alone, false, None)? == Verdict::Good
                    && self.run(check, &early, false, None)? == Verdict::Good
                    && self.run(check, &base, false, None)? == Verdict::Good
                    && self.run(check, &together, false, None)? == Verdict::Bad
                {
                    return Ok(Some(early));
                }
            }
        }
        Ok(None)
    }
}

fn transfer(repo: &Repo, from: &str, change: &str, onto: &str) -> Result<Option<String>> {
    merge_detached(
        repo,
        from,
        &repo.tree_of(onto)?,
        change,
        onto,
        "aigit-test: repair attribution",
    )
}
