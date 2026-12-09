//! In-process git configuration reads (`gix`).
use super::Inside;
use gix::bstr::ByteSlice;

/// Whether git reads the section too: it is from one of git's own files, or
/// from what the environment adds to them (`GIT_CONFIG_COUNT`). The library
/// keeps more in the same place: settings of its own, made from other
/// variables, and the one it is given here when a repository is opened.
fn of_git(section: &gix::config::file::Metadata) -> bool {
    use gix::config::Source::*;
    matches!(
        section.source,
        GitInstallation | System | Git | User | Local | Worktree | Env
    )
}

impl Inside {
    /// Whether configuration reads the same in every work tree. It does not
    /// where work trees have settings of their own, nor where a file is
    /// taken in on a condition (`includeIf`): git looks at the work tree it
    /// runs in and at the branch that is on there, each time it is asked.
    /// What was read here, once, is then not what git reads.
    fn one_configuration(&self) -> bool {
        let config = self.repo.config_snapshot();
        let on_condition = config.plumbing().sections_by_name("includeIf");
        config.boolean("extensions.worktreeConfig") != Some(true)
            && on_condition.is_none_or(|mut sections| sections.next().is_none())
    }

    /// Every value set for `key`, in the order git reads them (the last one
    /// counts). `None`: what is set depends on where it is asked.
    pub(crate) fn config(&self, key: &str) -> Option<Vec<String>> {
        if !self.one_configuration() {
            return None;
        }
        let config = self.repo.config_snapshot();
        let found = config.plumbing().strings_filter(key, of_git);
        Some(
            found
                .unwrap_or_default()
                .into_iter()
                .map(|value| value.to_str_lossy().into_owned())
                .collect(),
        )
    }

    /// Every value set for `key`, preserving implicit valueless keys as `None`
    /// (e.g. `[aigit]\n follow`) distinct from explicit empty values `Some("")`.
    /// Outer `None`: config depends on the work tree.
    pub(crate) fn config_opt(&self, key: &str) -> Option<Vec<Option<String>>> {
        let Some((section, rest)) = key.split_once('.') else {
            return Some(vec![]);
        };
        let normalized = crate::git::normalize_config_key(key);
        let section_lower = section.to_ascii_lowercase();
        let _ = rest;
        let entries = self.config_entries(&section_lower)?;
        Some(
            entries
                .into_iter()
                .filter_map(|(k, v)| (k == normalized).then_some(v))
                .collect(),
        )
    }

    /// Every key-value entry in sections named `name` (with any subsection),
    /// canonicalized to match `git config --null --get-regexp`: lowercase
    /// section and variable names, case-preserving subsection, normalized
    /// values, in config-read order. A key with no value at all (`[merge]
    /// renormalize`) is there with `None`, as `git config --null` prints it
    /// with no value. `None` for the whole: config depends on the work tree.
    pub(crate) fn config_entries(&self, name: &str) -> Option<Vec<(String, Option<String>)>> {
        if !self.one_configuration() {
            return None;
        }
        let config = self.repo.config_snapshot();
        let mut entries = vec![];
        if let Some(sections) = config.plumbing().sections_by_name_and_filter(name, of_git) {
            for section in sections {
                let mut prefix = section.header().name().to_str().ok()?.to_ascii_lowercase();
                prefix.push('.');
                if let Some(sub) = section.header().subsection_name() {
                    prefix.push_str(&sub.to_str_lossy());
                    prefix.push('.');
                }
                let expected = section.body().num_values();
                let mut seen = 0;
                for (key, value) in section.body() {
                    seen += 1;
                    let val =
                        if value.is_empty() && section.body().value_implicit(&key) == Some(None) {
                            None
                        } else {
                            Some(value.to_str_lossy().into_owned())
                        };
                    let full_key = format!("{prefix}{}", key.to_ascii_lowercase());
                    entries.push((full_key, val));
                }
                if seen != expected {
                    return None;
                }
            }
        }
        Some(entries)
    }

    /// Config entries that can change what `git merge-tree` gives
    /// (`git/policy.rs`): `merge.*`, `diff.*`, `filter.*` and four `core`
    /// keys, as `git config --null --get-regexp` gives them.
    pub(crate) fn merge_policy_config(&self) -> Option<Vec<(String, Option<String>)>> {
        let mut entries = vec![];
        for name in ["merge", "diff", "filter"] {
            entries.extend(self.config_entries(name)?);
        }
        for (k, v) in self.config_entries("core")? {
            if matches!(
                k.as_str(),
                "core.autocrlf" | "core.eol" | "core.ignorecase" | "core.attributesfile"
            ) {
                entries.push((k, v));
            }
        }
        Some(entries)
    }

    /// Whether the repository has no work tree of its own (`core.bare`).
    /// `None`: not known from here.
    pub(crate) fn bare(&self) -> Option<bool> {
        if !self.one_configuration() {
            return None;
        }
        self.repo.config_snapshot().boolean("core.bare")
    }
}
