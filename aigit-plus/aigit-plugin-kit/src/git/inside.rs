//! 只读 Git 仓库。守住和内核相同的打开条件，拿不准的查询交还原来的 Git 命令。
use super::{ConfigOriginEntry, RepoDirs};
use gix::bstr::ByteSlice;
use std::path::Path;

pub(super) fn open(dir: &Path) -> Option<gix::Repository> {
    if [
        "AIGIT_NO_LIB",
        "GIT_NAMESPACE",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_REPLACE_REF_BASE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
    ]
    .iter()
    .any(|name| std::env::var_os(name).is_some())
    {
        return None;
    }
    let options = gix::open::Options::default()
        .clone_without_trust()
        .open_path_as_is(true)
        .bail_if_untrusted(true)
        .strict_config(true)
        .config_overrides(["core.useReplaceRefs=false"]);
    let repo = gix::open_opts(dir, options).ok()?;
    let set = |key: &str| repo.config_snapshot().string(key);
    if repo.object_hash() != gix::hash::Kind::Sha1
        || set("extensions.refStorage").is_some_and(|kind| !kind.eq_ignore_ascii_case(b"files"))
        || set("core.worktree").is_some()
        || repo.common_dir().join("info/grafts").exists()
        || repo.common_dir().join("shallow").exists()
    {
        return None;
    }
    Some(repo)
}

pub(super) fn config(dirs: &RepoDirs) -> Option<Vec<(ConfigOriginEntry, bool)>> {
    let repo = open(&dirs.git_dir)?;
    let snapshot = repo.config_snapshot();
    let config = snapshot.plumbing();
    if snapshot.boolean("extensions.worktreeConfig") == Some(true)
        || config.sections_by_name("includeIf").is_some()
    {
        return None;
    }
    let mut entries = Vec::new();
    for section in config.sections() {
        use gix::config::Source::*;
        let meta = section.meta();
        let scope = match meta.source {
            GitInstallation | System => "system",
            Git | User => "global",
            Local => "local",
            Worktree => "worktree",
            Env => "command",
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
        let body = section.body();
        let names = body.value_names().collect::<Vec<_>>();
        let mut explicit = body.into_iter().peekable();
        for name in &names {
            let (value, has_value) = match explicit.peek() {
                Some((key, _)) if key == name => {
                    let value = explicit.next()?.1;
                    if value.is_empty()
                        && names
                            .iter()
                            .filter(|key| key.eq_ignore_ascii_case(name))
                            .count()
                            > 1
                    {
                        // The iterator emits empty bytes for both spellings. For
                        // repeated keys, value_implicit only describes the last one.
                        return None;
                    }
                    let has_value = !value.is_empty() || body.value_implicit(name) != Some(None);
                    (value, has_value)
                }
                _ if body.value_implicit(name) == Some(None) => (Default::default(), false),
                _ => return None,
            };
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
        if explicit.next().is_some() {
            return None;
        }
    }
    Some(entries)
}
