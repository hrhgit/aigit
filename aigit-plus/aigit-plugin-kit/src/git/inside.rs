//! 只读 Git 仓库。守住和内核相同的打开条件，拿不准的查询交还原来的 Git 命令。
mod history;
mod read;

use super::{ConfigOriginEntry, RepoDirs};
use gix::bstr::ByteSlice;
use std::path::Path;

pub(super) fn open(dir: &Path) -> Option<gix::Repository> {
    aigit_git_env::for_library()?;
    open_checked(dir)
}

fn open_checked(dir: &Path) -> Option<gix::Repository> {
    // 临时设置由下方按原顺序补上，避免 gix 合并同名小节。
    let mut permissions = gix::open::Permissions::default();
    permissions.config.env = false;
    let options = gix::open::Options::default()
        .clone_without_trust()
        .permissions(permissions)
        .open_path_as_is(true)
        .bail_if_untrusted(true)
        .strict_config(true)
        .config_overrides(["core.useReplaceRefs=false"]);
    let repo = gix::open_opts(dir, options).ok()?;
    let config = repo.config_snapshot();
    let set = |key: &str| config.string(key);
    if repo.object_hash() != gix::hash::Kind::Sha1
        || set("extensions.refStorage").is_some_and(|kind| !kind.eq_ignore_ascii_case(b"files"))
        || set("core.worktree").is_some()
        || config.boolean("extensions.worktreeConfig") == Some(true)
        || config.plumbing().sections_by_name("includeIf").is_some()
        || repo.common_dir().join("info/grafts").exists()
        || repo.common_dir().join("shallow").exists()
    {
        return None;
    }
    Some(repo)
}

pub(super) fn config(dirs: &RepoDirs) -> Option<Vec<(ConfigOriginEntry, bool)>> {
    let transport = aigit_git_env::for_library()?;
    let repo = open_checked(&dirs.git_dir)?;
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

pub(super) fn enable_reads() {
    use super::read::{IN_PROCESS, ReadBackend};
    let _ = IN_PROCESS.set(ReadBackend {
        verify: read::verify,
        refs: read::refs,
        objects: read::objects,
        missing_commits: read::commit_types,
        log_records: history::records,
    });
}
