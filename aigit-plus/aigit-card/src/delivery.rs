use crate::{
    card::Card,
    history::{LandingState, TrunkState},
};
use aigit_plugin_kit::{
    Result, center,
    git::{self, Git},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::HashSet, path::Path};

/// 把待核对的版本再并入落地树。没有冲突且树不变，说明这一版的差异已在落地中。
pub fn in_landing(git: &Git, dir: &Path, base: &str, version: &str, commit: &str) -> Result<bool> {
    let tree = git.tree_of(commit)?;
    let merged = center::request(
        dir,
        &json!({"op":"merge", "base":base, "tree":tree, "theirs":version, "on_disk":true}),
    )?;
    Ok(merged["tree"].as_str() == Some(&tree)
        && merged["conflicts"].as_array().is_some_and(Vec::is_empty))
}

fn changed_paths(git: &Git, from: &str, to: &str) -> Result<HashSet<Vec<u8>>> {
    let diff = git.checked(&[
        "diff-tree",
        "--no-commit-id",
        "--name-only",
        "--no-renames",
        "-r",
        "-z",
        from,
        to,
    ])?;
    Ok(diff
        .stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect())
}

/// 一份交付可以有多次落地。空清单表示已核实无改动，外层 None 表示尚无完整清单。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Delivery(Vec<Landing>);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Landing {
    version: Option<String>,
    commit: String,
}

impl Delivery {
    pub fn add(&mut self, version: &str, commit: &str) {
        self.0.push(Landing {
            version: Some(version.into()),
            commit: commit.into(),
        });
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// 接手后本卡实际落地的文件可以替换草稿中的同一文件。
    pub fn covers_draft(
        &self,
        git: &Git,
        dir: &Path,
        base: &str,
        version: &str,
        own_landings: &[String],
    ) -> Result<bool> {
        if self
            .0
            .iter()
            .any(|landing| in_landing(git, dir, base, version, &landing.commit).unwrap_or(false))
        {
            return Ok(true);
        }
        let mut remaining = changed_paths(git, base, version)?;
        for commit in own_landings {
            let paths = changed_paths(git, &format!("{commit}^"), commit)?;
            remaining.retain(|path| !paths.contains(path));
            if remaining.is_empty() {
                break;
            }
        }
        Ok(remaining.is_empty())
    }

    fn extend(&mut self, other: Self) {
        for landing in other.0 {
            if !self.0.contains(&landing) {
                self.0.push(landing);
            }
        }
    }

    /// 每份交付都须仍在本机主干上。同一版本有新落地时，旧撤回或停放不再挡住它。
    pub fn status(&self, git: &Git, trunk: &TrunkState) -> Result<LandingState> {
        let mut result = LandingState::Live;
        for landing in &self.0 {
            let status = trunk.status(git, &landing.commit)?;
            if status == LandingState::Live {
                continue;
            }
            let legacy_version = if landing.version.is_none() && status != LandingState::Missing {
                git::trailers(
                    &git.ok(&["show", "-s", "--format=%B", &landing.commit])?,
                    "Aigit-Version",
                )
                .pop()
            } else {
                None
            };
            if let Some(version) = landing.version.as_deref().or(legacy_version.as_deref())
                && trunk.has_relanding(git, version)?
            {
                continue;
            }
            match status {
                LandingState::Reverted | LandingState::Parked => return Ok(status),
                _ => result = status,
            }
        }
        Ok(result)
    }
}

impl Card {
    /// 发卡与执行记录须指向同一个完成结果。已经核实的落地不会因一份较薄的转述丢失。
    pub fn delivery_for(&self, worker: &Self) -> Option<Delivery> {
        let mut delivery = self.complete_delivery();
        let older = (worker.generation, worker.ordered_at()) < (self.generation, self.ordered_at());
        if std::ptr::eq(self, worker) || older {
            return delivery;
        }
        let same_completion = self.done()
            && worker.done()
            && worker.end == self.end
            && worker.result == self.result
            && worker.execution_results == self.execution_results;
        if !same_completion || !worker.pending.is_empty() {
            return None;
        }
        if let Some(new) = worker.complete_delivery()
            && delivery.as_ref() != Some(&new)
        {
            delivery.get_or_insert_default().extend(new);
        }
        delivery
    }

    pub fn complete_delivery(&self) -> Option<Delivery> {
        if !self.done() || !self.pending.is_empty() {
            return None;
        }
        if self.machine.is_some() || self.plan.on.is_some() {
            return self.delivery.clone();
        }
        let mut delivery = self.local_delivery.clone()?;
        if let Some(handoff) = &self.handoff {
            for record in &handoff.history {
                if record.delivery_unknown {
                    return None;
                }
                if let Some(prior) = &record.delivery {
                    delivery.0.extend_from_slice(&prior.0);
                } else if !record.landed.is_empty() {
                    // 较早的交接仍有落地提交号。到达本机后从提交本身找版本号。
                    delivery
                        .0
                        .extend(record.landed.iter().map(|commit| Landing {
                            version: None,
                            commit: commit.clone(),
                        }));
                } else if !record.actual.is_empty() && record.pending.is_empty() {
                    return None;
                }
            }
        }
        Some(delivery)
    }
}
