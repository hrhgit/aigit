use super::Inside;

impl Inside {
    /// Config entries that can change what `git merge-tree` gives
    /// (`git/policy.rs`): sections and `core.*` keys from the single whitelist
    /// in `git::policy`, as `git config --null --get-regexp` gives them.
    pub(crate) fn merge_policy_config(&self) -> Option<Vec<(String, Option<String>)>> {
        let mut entries = vec![];
        for name in crate::git::POLICY_SECTIONS {
            entries.extend(self.config_entries(name)?);
        }
        for (k, v) in self.config_entries("core")? {
            if crate::git::POLICY_CORE_KEYS.contains(&k.as_str()) {
                entries.push((k, v));
            }
        }
        Some(entries)
    }
}
