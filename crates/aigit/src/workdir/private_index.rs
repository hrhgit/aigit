//! Scratch index names identify both the invocation and the group its Git
//! children inherit. The parent PID by itself cannot rule out a surviving Git.
use aigit_core::error::Result;
use aigit_core::platform::{current_process_group, process_group_gone, process_group_scope};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) fn path(gitdir: &Path, kind: &str) -> Result<PathBuf> {
    static OWNER: OnceLock<String> = OnceLock::new();
    static SERIAL: AtomicUsize = AtomicUsize::new(0);
    if OWNER.get().is_none() {
        let nonce = aigit_core::names::new_id()?;
        let scope = process_group_scope().unwrap_or("unknown");
        let _ = OWNER.set(format!(
            "{}.g{}.{scope}.{nonce}",
            std::process::id(),
            current_process_group()
        ));
    }
    let owner = OWNER.get().expect("scratch index owner initialized");
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    Ok(gitdir.join(format!("aigit-index.{kind}.{owner}.{serial}")))
}

pub(super) fn remove(path: &Path) {
    let _ = fs::remove_file(path);
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".lock");
    let _ = fs::remove_file(lock);
}

fn group_of(name: &str, scope: &str) -> Option<u32> {
    let name = name
        .strip_suffix("~pid.lock")
        .or_else(|| name.strip_suffix(".lock"))
        .unwrap_or(name);
    let mut parts = name.strip_prefix("aigit-index.")?.split('.');
    if !matches!(parts.next()?, "tmp" | "edit") {
        return None;
    }
    let _: u32 = parts.next()?.parse().ok()?;
    let group = parts.next()?.strip_prefix('g')?.parse().ok()?;
    if parts.next()? != scope {
        return None;
    }
    let nonce = parts.next()?;
    if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let _: usize = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some(group)
}

/// Called under the workdir lock on write opens. Legacy files do not record
/// the group, and a reused group ID conservatively postpones collection.
pub(super) fn collect(gitdir: &Path) {
    let Some(scope) = process_group_scope() else {
        return;
    };
    let Ok(entries) = fs::read_dir(gitdir) else {
        return;
    };
    let mut gone = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(group) = name.to_str().and_then(|name| group_of(name, scope))
            && entry.file_type().is_ok_and(|ty| ty.is_file())
            && *gone
                .entry(group)
                .or_insert_with(|| process_group_gone(group))
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}
