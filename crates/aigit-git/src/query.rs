//! One-shot reads with strict configuration and Git command semantics.
mod history;
mod read;
use crate::{
    ConfigOriginEntry,
    repository::{self, Config},
};
use gix::bstr::ByteSlice;
pub use history::records;
pub use read::{commit_types, objects, refs, verify};
use std::path::Path;

fn open(dir: &Path) -> Option<gix::Repository> {
    crate::env::for_library()?;
    repository::open(dir, Config::Strict)
}

pub fn config(dir: &Path) -> Option<Vec<(ConfigOriginEntry, bool)>> {
    let transport = crate::env::for_library()?;
    let repo = repository::open(dir, Config::Strict)?;
    let snapshot = repo.config_snapshot();
    let config = snapshot.plumbing();
    let mut entries = Vec::new();
    for section in config.sections() {
        use gix::config::Source::*;
        let meta = section.meta();
        let scope = match meta.source {
            GitInstallation | System => "system",
            Git | User => "global",
            Local => "local",
            Worktree => "worktree",
            _ => continue,
        };
        let path = meta.path.as_ref()?;
        let origin = format!("file:{}", path.to_str()?);
        let mut prefix = section.header().name().to_str().ok()?.to_ascii_lowercase();
        prefix.push('.');
        if let Some(sub) = section.header().subsection_name() {
            prefix.push_str(sub.to_str().ok()?);
            prefix.push('.');
        }
        let syntax = gix::config::parse::Events::from_bytes(&section.to_bstring(), None).ok()?;
        let mut separators = Vec::new();
        for event in syntax.iter() {
            use gix::config::parse::EventRef::*;
            match event {
                SectionValueName(_) => separators.push(false),
                KeyValueSeparator => *separators.last_mut()? = true,
                _ => {}
            }
        }
        let body: Vec<_> = section.body().into_iter().collect();
        if body.len() != separators.len() {
            return None;
        }
        for ((name, value), has_value) in body.into_iter().zip(separators) {
            let key = format!("{prefix}{}", name.to_ascii_lowercase());
            if key == "include.path" {
                // Git 保留来源路径里的相对段，gix 可能将其规范化。
                return None;
            }
            entries.push((
                ConfigOriginEntry {
                    scope: scope.to_owned(),
                    origin: origin.clone(),
                    key,
                    value: value.to_str_lossy().into_owned(),
                    raw_value: value.to_vec(),
                },
                has_value,
            ));
        }
    }
    for (key, value) in transport {
        entries.push((
            ConfigOriginEntry {
                scope: "command".into(),
                origin: "command line:".into(),
                key,
                raw_value: value.as_bytes().to_vec(),
                value,
            },
            true,
        ));
    }
    Some(entries)
}
