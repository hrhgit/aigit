//! 运行机发布仍活跃的用例消失、跳过事实。接收机只增删有变化的警报，
//! 由自己查落地和目录归属，原来的警报保留本地送达状态。
use super::validate_id;
use crate::config::Config;
use crate::git::Repo;
use crate::gone_store::GoneAlarm;
use crate::regression::{self, CaseDiff, GonePlan};
use crate::state::StateDb;
use crate::{Result, err};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Fact {
    key: String,
    culprit: String,
    created_at: i64,
    gone: Vec<String>,
    skipped: Vec<String>,
    added: Vec<String>,
}

impl From<GoneAlarm> for Fact {
    fn from(alarm: GoneAlarm) -> Self {
        Self {
            key: alarm.block_key,
            culprit: alarm.commit_sha,
            created_at: alarm.created_at,
            gone: alarm.gone_tests,
            skipped: alarm.skipped_tests,
            added: alarm.added_tests,
        }
    }
}

pub(crate) struct Received {
    pub oid: String,
    pub removed: Vec<i64>,
    pub added: Vec<(String, GonePlan)>,
}

pub(super) fn snapshot(db: &StateDb, config: &Config) -> Result<Vec<Fact>> {
    Ok(db
        .list_gone_alarms(0)?
        .into_iter()
        .filter(|a| config.has_unit_key(&a.block_key))
        .map(Fact::from)
        .collect())
}

pub(super) fn changes(
    repo: &Repo,
    db: &StateDb,
    config: &Config,
    main: &str,
    facts: Vec<Fact>,
    blob: &str,
) -> Result<Received> {
    let mut old: BTreeMap<_, _> = db
        .list_gone_alarms(0)?
        .into_iter()
        .map(|alarm| {
            let id = alarm.id;
            (Fact::from(alarm), id)
        })
        .collect();
    let mut added = Vec::new();
    let units = config.units();
    let cutoff = crate::now() - 86400 * i64::from(config.gone_days);
    for fact in facts {
        if fact.created_at < cutoff || old.remove(&fact).is_some() {
            continue;
        }
        let Some(unit) = units.iter().find(|unit| unit.key == fact.key) else {
            return err("format", "用例变化引用了未配置的测试块");
        };
        validate_id(&fact.culprit)?;
        let diff = CaseDiff {
            gone: fact.gone,
            skipped: fact.skipped,
            added: fact.added,
            ..CaseDiff::default()
        };
        if !diff.has_regression() || !repo.is_ancestor(&fact.culprit, main)? {
            return err(
                "format",
                "用例变化缺少消失或跳过的用例，或归因提交不属于该主干",
            );
        }
        let plan = regression::plan_gone(repo, config, unit, fact.culprit, diff, fact.created_at);
        added.push((fact.key, plan));
    }
    Ok(Received {
        oid: blob.to_owned(),
        removed: old.into_values().collect(),
        added,
    })
}
