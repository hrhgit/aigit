//! Local delivery receipts. The delivery lock keeps sync and inbox from
//! checking and replaying the same handoff at the same time.
use aigit_plugin_kit::{Error, Result, fsutil, git::Git};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

pub(super) fn try_lock(git: &Git) -> Result<Option<fsutil::FileLock>> {
    let path = fsutil::common_file_lock_path(&git.common_dir, "aigit-message-delivery")
        .map_err(|error| Error::new("io", error.to_string()))?;
    fsutil::try_lock_exclusive_checked(&path).map_err(|error| Error::new("io", error.to_string()))
}

pub(super) struct Receipts {
    path: PathBuf,
    by_message: BTreeMap<String, BTreeMap<String, Value>>,
}

impl Receipts {
    pub fn read(git: &Git) -> Result<Self> {
        let path = git.data_dir.join("message/deliveries.json");
        let by_message = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => return Err(Error::new("io", error.to_string())),
        };
        Ok(Self { path, by_message })
    }

    pub fn get(&self, id: &str, agent: &str) -> Option<&Value> {
        self.by_message.get(id)?.get(agent)
    }

    pub fn attempts(&self, id: &str, filter: Option<(&str, Option<&str>)>) -> Vec<Value> {
        self.by_message
            .get(id)
            .into_iter()
            .flatten()
            .filter(|(host, attempt)| {
                filter.is_none_or(|(agent, session)| {
                    agent == *host
                        && session.is_none_or(|id| attempt["session"].as_str() == Some(id))
                })
            })
            .map(|(_, attempt)| attempt.clone())
            .collect()
    }

    /// Call only with the delivery lock held. Claims are durable before I/O.
    pub fn record(&mut self, id: &str, agent: &str, attempt: &Value) -> Result<()> {
        let recipients = self.by_message.entry(id.to_owned()).or_default();
        // 插话只针对当时正在做的那一步。明确失败后不能在下次同步打断另一轮。
        let failed_steer = attempt["route"] == "steer" && attempt["outcome"]["status"] == "failed";
        if failed_steer
            || matches!(
                attempt["outcome"]["status"].as_str(),
                Some(
                    "steered"
                        | "hook_accepted"
                        | "queued"
                        | "delivered"
                        | "uncertain"
                        | "dispatched"
                )
            )
        {
            recipients.insert(agent.to_owned(), attempt.clone());
        } else {
            recipients.remove(agent);
            if recipients.is_empty() {
                self.by_message.remove(id);
            }
        }
        fsutil::write_atomic(
            &self.path,
            &serde_json::to_vec(&self.by_message)?,
            true,
            true,
        )
        .map_err(|error| Error::new("io", error.to_string()))
    }
}
