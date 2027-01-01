//! Sufficient evidence to omit an extra entry from a clean snapshot. A
//! positive rule here overrides global exclusions. If a later negative rule
//! might bring the entry back into view, let Git evaluate the whole scan.
use gix::bstr::ByteSlice;
use gix::glob::{Pattern, pattern::Case, wildmatch::Mode};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Default)]
pub(super) struct Excludes {
    local: HashMap<String, Vec<Pattern>>,
    common: Option<Vec<Pattern>>,
}

fn rules(file: &Path) -> Option<Vec<Pattern>> {
    match file.symlink_metadata() {
        Ok(meta) if meta.is_file() => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(Vec::new()),
        _ => return None,
    }
    let text = fs::read_to_string(file).ok()?;
    if !text.is_ascii() || text.contains('\0') {
        return None;
    }
    let mut rules = Vec::new();
    for line in text.lines() {
        if line.starts_with('!') {
            return None;
        }
        // Only literal names/paths and simple suffixes such as *.swp.
        // Other positive rules cannot invalidate a match.
        if line.starts_with('#')
            || line.ends_with(' ')
            || line.contains(['\\', '[', '?', '\r'])
            || line.strip_prefix('*').unwrap_or(line).contains('*')
            || (line.starts_with('*') && line.contains('/'))
        {
            continue;
        }
        if let Some(rule) = Pattern::from_bytes(line.as_bytes()) {
            rules.push(rule);
        }
    }
    Some(rules)
}

fn matches(rules: &[Pattern], path: &str, directory: bool) -> bool {
    let basename = path.rfind('/').map(|i| i + 1);
    rules.iter().any(|rule| {
        rule.matches_repo_relative_path(
            path.as_bytes().as_bstr(),
            basename,
            Some(directory),
            Case::Sensitive,
            Mode::NO_MATCH_SLASH_LITERAL,
        )
    })
}

impl Excludes {
    /// Called only for an entry absent from the index, or a directory
    /// without tracked descendants. Read each source at most once per scan.
    pub(super) fn ignored(
        &mut self,
        root: &Path,
        common: &Path,
        path: &str,
        directory: bool,
    ) -> Option<bool> {
        // Check highest precedence first: the closest .gitignore. A match
        // allows us to skip all lower-precedence sources.
        let mut end = path.len();
        loop {
            let start = path[..end].rfind('/').map_or(0, |pos| pos + 1);
            let prefix = &path[..start];
            let local = if let Some(list) = self.local.get(prefix) {
                list
            } else {
                self.local
                    .entry(prefix.into())
                    .or_insert(rules(&root.join(prefix).join(".gitignore"))?)
            };
            if matches(local, &path[start..], directory) {
                return Some(true);
            }
            if start == 0 {
                break;
            }
            end = start - 1;
        }
        if self.common.is_none() {
            self.common = Some(rules(&common.join("info/exclude"))?);
        }
        Some(matches(self.common.as_ref()?, path, directory))
    }
}
