use std::{collections::BTreeMap, path::Path, sync::OnceLock};

type RefList = BTreeMap<String, String>;
type Objects = Vec<Option<Vec<u8>>>;

pub(super) struct ReadBackend {
    pub verify: fn(&Path, &str) -> Option<String>,
    pub refs: fn(&Path, &[&str]) -> Option<RefList>,
    pub objects: fn(&Path, &[&str], bool) -> Option<Objects>,
    pub log_records: fn(&Path, &[&str]) -> Option<Vec<String>>,
    pub missing_commits: fn(&Path, &[String]) -> Option<Vec<String>>,
}

pub(super) static IN_PROCESS: OnceLock<ReadBackend> = OnceLock::new();

impl super::Git {
    pub(super) fn verify_in_process(&self, spec: &str) -> Option<String> {
        IN_PROCESS
            .get()
            .and_then(|backend| (backend.verify)(&self.common_dir, spec))
    }
}
