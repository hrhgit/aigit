//! Host-specific adapters are separated by host. Shared host helpers live here.

pub mod agy;
pub mod claude;
pub mod codex;
pub mod dsh;

use crate::contract::Host;
use std::path::PathBuf;

/// Parse file headers from the patch format used by Codex and dsh.
/// `Some([])` means a recognized empty patch. `None` means the input did not
/// contain a patch marker or a file header.
pub(super) fn parse_apply_patch_paths(patch: &str) -> Option<Vec<PathBuf>> {
    const PATH_HEADERS: [&str; 4] = [
        "*** Add File: ",
        "*** Update File: ",
        "*** Delete File: ",
        "*** Move to: ",
    ];

    let mut paths = Vec::new();
    for raw_line in patch.lines() {
        // Patch content lines start with `+`, `-`, or a space. Keep leading
        // whitespace significant so content cannot be mistaken for a header.
        let line = raw_line.trim_end_matches('\r').trim_end();
        if let Some(path) = PATH_HEADERS
            .iter()
            .find_map(|header| line.strip_prefix(header))
            && !path.is_empty()
        {
            let path = PathBuf::from(path);
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }

    let mut lines = patch.trim().lines().map(str::trim);
    let empty = lines.next() == Some("*** Begin Patch")
        && lines.next() == Some("*** End Patch")
        && lines.next().is_none();
    (!paths.is_empty() || empty).then_some(paths)
}

pub fn all() -> Vec<Box<dyn Host>> {
    vec![
        Box::new(claude::Claude),
        Box::new(codex::Codex),
        Box::new(agy::Agy),
        Box::new(dsh::Dsh),
    ]
}

pub fn by_name(name: &str) -> Option<Box<dyn Host>> {
    all().into_iter().find(|host| host.name() == name)
}
