//! 统一拼装目录名、改动短号与主干提交短号，供命中提示与状态渲染共用。
//!
//! 照内核 `aigit status`（`crates/aigit/src/queue_text.rs`）的做法：
//! 目录取路径最后一段，若多个目录重名则退回完整路径；说到别的目录写 `目录 <名>（<改动短号>）`，
//! 说到主干写 `主干的 <提交短号>`。

use crate::aigit::OpenChange;
use crate::short_id;
use crate::state::Hit;
use std::collections::HashMap;
use std::path::Path;

/// 补齐每条命中的 `dir` 与未落地另一方的 `other_dir`。
pub fn attach_dirs(hits: &mut [Hit], changes: &[OpenChange]) {
    let by_id: HashMap<&str, &str> = changes
        .iter()
        .filter_map(|c| c.dir_path.as_deref().map(|p| (c.id.as_str(), p)))
        .collect();
    for h in hits {
        if h.dir.is_none() {
            h.dir = by_id.get(h.change.as_str()).map(|s| (*s).to_string());
        }
        if !h.other_landed && h.other_dir.is_none() {
            h.other_dir = h
                .other
                .as_deref()
                .and_then(|id| by_id.get(id))
                .map(|s| (*s).to_string());
        }
    }
}

/// 收集命中与在途改动里涉及到的全部目录路径，供 `dir_display_name` 判重。
pub fn collect_dirs<'a>(hits: &'a [Hit], changes: &'a [OpenChange]) -> Vec<&'a str> {
    let mut dirs = Vec::new();
    for c in changes {
        if let Some(p) = c.dir_path.as_deref() {
            dirs.push(p);
        }
    }
    for h in hits {
        if let Some(p) = h.dir.as_deref() {
            dirs.push(p);
        }
        if let Some(p) = h.other_dir.as_deref() {
            dirs.push(p);
        }
    }
    dirs.sort_unstable();
    dirs.dedup();
    dirs
}

/// 路径的展示名：优先取末段目录名，若 `all_dirs` 中另有不同路径共享同一末段名，则保留完整路径。
pub fn dir_display_name<'a>(dir: &'a str, all_dirs: &[&str]) -> &'a str {
    fn base(d: &str) -> Option<&str> {
        Path::new(d).file_name().and_then(|n| n.to_str())
    }
    match base(dir) {
        Some(b) if !b.is_empty() && all_dirs.iter().all(|&d| d == dir || base(d) != Some(b)) => b,
        _ => dir,
    }
}

/// 另一个并行目录的统一称呼：`目录 <名>（<改动短号>）`。
pub fn peer_label(dir: Option<&str>, change: Option<&str>, all_dirs: &[&str]) -> String {
    match (
        dir.filter(|s| !s.is_empty()),
        change.filter(|s| !s.is_empty()),
    ) {
        (Some(d), Some(c)) => format!("目录 {}（{}）", dir_display_name(d, all_dirs), short_id(c)),
        (Some(d), None) => format!("目录 {}", dir_display_name(d, all_dirs)),
        (None, Some(c)) => format!("并行目录（{}）", short_id(c)),
        (None, None) => "另一个并行工作目录".to_string(),
    }
}

/// 主干那一边的统一称呼：`主干的 <提交短号>`（旧记录缺提交号时退回 `主干 \`aigit/main\``）。
pub fn main_label(commit: Option<&str>) -> String {
    match commit.filter(|s| !s.is_empty()) {
        Some(c) => format!("主干的 {}", short_id(c)),
        None => "主干 `aigit/main`".to_string(),
    }
}

pub fn hit_peer_label(h: &Hit, all_dirs: &[&str]) -> String {
    peer_label(h.other_dir.as_deref(), h.other.as_deref(), all_dirs)
}

pub fn hit_main_label(h: &Hit) -> String {
    main_label(h.other_commit.as_deref())
}

/// 先扩后收场景下，以被影响方（`h.dir` / `h.change`）作为“对方目录”的称呼。
pub fn target_peer_label(h: &Hit, all_dirs: &[&str]) -> String {
    peer_label(h.dir.as_deref(), Some(h.change.as_str()), all_dirs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_display_name_uses_basename_unless_colliding() {
        let unique = ["/wt/uprole", "/wt/upwire"];
        assert_eq!(dir_display_name("/wt/uprole", &unique), "uprole");

        let collide = ["/a/wt", "/b/wt"];
        assert_eq!(dir_display_name("/a/wt", &collide), "/a/wt");
    }

    #[test]
    fn peer_and_main_labels_format_consistently() {
        assert_eq!(
            peer_label(
                Some("/home/user/wt/uprole"),
                Some("070ddeeade96d9f3630d85da2974c415"),
                &["/home/user/wt/uprole", "/home/user/wt/upwire"],
            ),
            "目录 uprole（070ddeea）"
        );
        assert_eq!(
            main_label(Some("006b422e7c24191e797eeb93748d6044acf7312f")),
            "主干的 006b422e"
        );
        assert_eq!(main_label(None), "主干 `aigit/main`");
    }
}
