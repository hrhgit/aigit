//! 随包宿主清单与工作目录标签工具。

pub use aigit_host_kit::Bundled as Host;

use std::collections::HashMap;
use std::path::PathBuf;

/// 批量计算与 `dirs` 一一对应的简短标签（O(N)）。
pub fn dir_labels(dirs: &[PathBuf]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(dirs.len());
    for dir in dirs {
        if let Some(name) = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
        {
            *counts.entry(name).or_insert(0) += 1;
        }
    }
    dirs.iter()
        .map(|dir| {
            if let Some(name) = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                && counts.get(&name).copied().unwrap_or(0) <= 1
            {
                return name;
            }
            dir.display().to_string()
        })
        .collect()
}
