//! Notify interested plugins after committing a change to failure facts.

use crate::Result;
use crate::git::Repo;
use crate::state::{FailureRow, failure_rows};
use aigit_plugin_kit::{aigit, platform};
use rusqlite::Connection;
use std::collections::BTreeMap;

pub(crate) fn subscribers(repo: &Repo) -> Result<Vec<String>> {
    let configured: BTreeMap<_, _> = repo
        .config_regexp(r"^aigit-test\.changed\.[a-z0-9][a-z0-9_.-]*$")?
        .into_iter()
        .collect();
    Ok(configured
        .into_iter()
        .filter_map(|(key, version)| {
            if version == "v1" {
                key.strip_prefix("aigit-test.changed.").map(str::to_owned)
            } else {
                None
            }
        })
        .collect())
}

pub(crate) struct Watch {
    plugins: Vec<String>,
    before: Vec<FailureRow>,
}

impl Watch {
    pub(crate) fn start(plugins: Vec<String>, db: &Connection) -> Result<Self> {
        let before = if plugins.is_empty() {
            Vec::new()
        } else {
            facts(db)?
        };
        Ok(Self { plugins, before })
    }

    pub(crate) fn finish(self, db: &Connection) -> Result<Vec<String>> {
        if self.plugins.is_empty() || self.before == facts(db)? {
            return Ok(Vec::new());
        }
        Ok(self.plugins)
    }
}

fn facts(db: &Connection) -> Result<Vec<FailureRow>> {
    let mut rows = failure_rows(db)?;
    for row in &mut rows {
        row.updated_at = 0;
    }
    Ok(rows)
}

pub(crate) fn notify(repo: &Repo, plugins: Vec<String>) {
    let exe = aigit::exe();
    let log = repo.state_dir.join("changed.log");
    for name in plugins {
        let Some(program) = aigit::find_plugin(repo, &name) else {
            aigit_plugin_kit::warn!("aigit-test：找不到失败条目通知程序 aigit-{name}");
            continue;
        };
        if let Err(err) = platform::spawn_detached(
            &program,
            &["failures-changed"],
            &repo.common_dir,
            &log,
            &[("AIGIT_EXE", &exe)],
        ) {
            aigit_plugin_kit::warn!("aigit-test：无法通知 aigit-{name}：{err}");
        }
    }
}
