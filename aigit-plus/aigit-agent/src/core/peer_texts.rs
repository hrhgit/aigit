//! Peer-conflict phrasing (`peer_group`, `peer_group_template`, and unambiguous
//! directory display names), split out of `texts.rs` to keep each file concise
//! and focused on one subject.

use super::peer::{PeerActivity, PeerMeta};
use super::texts::{FILES, PEER_TEMPLATE, fill_at};
use std::collections::BTreeMap;

/// Short display name for a workdir path: basename unless another distinct path
/// in `all_dirs` shares the same basename.
pub fn dir_display_name<'a>(dir: &'a str, all_dirs: &[&str]) -> &'a str {
    fn base(d: &str) -> Option<&str> {
        std::path::Path::new(d).file_name().and_then(|n| n.to_str())
    }
    match base(dir) {
        Some(b) if !b.is_empty() && all_dirs.iter().all(|&d| d == dir || base(d) != Some(b)) => b,
        _ => dir,
    }
}

fn short_change(id: &str) -> &str {
    match id.char_indices().nth(8) {
        Some((idx, _)) => &id[..idx],
        None => id,
    }
}

fn space_after(s: &str) -> &'static str {
    if s.ends_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '`' | '/' | '_' | '-' | '.'))
    {
        " "
    } else {
        ""
    }
}

fn peer_label_standalone(peer: &PeerMeta, all_dirs: &[&str]) -> String {
    if let Some(dir) = peer.dir.as_deref().filter(|d| !d.is_empty()) {
        return format!("目录 {}", dir_display_name(dir, all_dirs));
    }
    let id = short_change(&peer.change);
    if peer.dir_gone && !id.is_empty() {
        format!("已不在的目录（{id}）")
    } else if !id.is_empty() {
        format!("另一个工作目录（{id}）")
    } else {
        "另一个工作目录".to_string()
    }
}

fn active_peers_subject(peers: &[&PeerMeta], all_dirs: &[&str]) -> String {
    let all_live_dirs = !peers.is_empty()
        && peers
            .iter()
            .all(|p| p.dir.as_deref().is_some_and(|d| !d.is_empty()));
    if all_live_dirs {
        let names: Vec<&str> = peers
            .iter()
            .filter_map(|p| p.dir.as_deref())
            .map(|d| dir_display_name(d, all_dirs))
            .collect();
        format!("目录 {}", names.join("、"))
    } else {
        peers
            .iter()
            .map(|p| peer_label_standalone(p, all_dirs))
            .collect::<Vec<_>>()
            .join("、")
    }
}

fn stale_reason(activity: &PeerActivity) -> String {
    match *activity {
        PeerActivity::Ended => "会话已结束".to_string(),
        PeerActivity::Quiet { secs } if secs >= 60 => format!("{} 分钟没动", secs / 60),
        PeerActivity::Quiet { secs } => format!("{secs} 秒没动"),
        PeerActivity::Active => String::new(),
    }
}

fn stale_peer_item(peer: &PeerMeta, all_dirs: &[&str]) -> String {
    let reason = stale_reason(&peer.activity);
    if let Some(dir) = peer.dir.as_deref().filter(|d| !d.is_empty()) {
        return format!("目录 {}（{reason}）", dir_display_name(dir, all_dirs));
    }
    let id = short_change(&peer.change);
    if peer.dir_gone && !id.is_empty() {
        if reason.is_empty() {
            format!("已不在的目录（{id}）")
        } else {
            format!("已不在的目录（{id}，{reason}）")
        }
    } else if !id.is_empty() {
        format!("另一个工作目录（{id}，{reason}）")
    } else {
        format!("另一个工作目录（{reason}）")
    }
}

fn stale_close_action(stale: &[&PeerMeta]) -> String {
    let cmds: Vec<String> = stale
        .iter()
        .map(|p| short_change(&p.change))
        .filter(|id| !id.is_empty())
        .map(|id| format!("`aigit close {id}`"))
        .collect();
    match cmds.as_slice() {
        [] => String::new(),
        [only] => format!("它要是已经不用了，运行 {only}"),
        many => format!("要是已经不用了，分别运行 {}", many.join("、")),
    }
}

/// Unified per-file template (`{files}`) for one or more conflicting peers on
/// the same files, distinguishing active parallel work from ended/quiet dirs
/// and offering a single concrete close command when stale.
pub fn peer_group_template(peers: &[&PeerMeta], all_dirs: &[&str]) -> String {
    let is_stale = |p: &&PeerMeta| p.dir_gone || p.activity != PeerActivity::Active;
    let active: Vec<&PeerMeta> = peers.iter().copied().filter(|p| !is_stale(p)).collect();
    let stale: Vec<&PeerMeta> = peers.iter().copied().filter(is_stale).collect();
    match (active.is_empty(), stale.is_empty()) {
        (true, true) => PEER_TEMPLATE.to_string(),
        (false, true) => {
            let who = active_peers_subject(&active, all_dirs);
            let sp = space_after(&who);
            let pron = if active.len() > 1 { "它们" } else { "它" };
            format!(
                "{who}{sp}也在改 {FILES}，{pron}还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。"
            )
        }
        (true, false) => {
            let who = stale
                .iter()
                .map(|p| stale_peer_item(p, all_dirs))
                .collect::<Vec<_>>()
                .join("、");
            let action = stale_close_action(&stale);
            if action.is_empty() {
                format!("{who}里还留着未进主干的修改，也改了 {FILES}。")
            } else {
                format!("{who}里还留着未进主干的修改，也改了 {FILES}；{action}。")
            }
        }
        (false, false) => {
            let active_who = active_peers_subject(&active, all_dirs);
            let sp = space_after(&active_who);
            let pron = if active.len() > 1 { "它们" } else { "它" };
            let stale_who = stale
                .iter()
                .map(|p| stale_peer_item(p, all_dirs))
                .collect::<Vec<_>>()
                .join("、");
            let action = stale_close_action(&stale);
            let stale_tail = if action.is_empty() {
                format!("另外{stale_who}里还留着未进主干的修改也改了这些文件。")
            } else {
                format!("另外{stale_who}里还留着未进主干的修改也改了这些文件，{action}。")
            };
            format!(
                "{active_who}{sp}也在改 {FILES}，{pron}还没进主干（尽量别动同一段；对方先进主干的话，你这边要合一次）；{stale_tail}"
            )
        }
    }
}

pub fn peer_group(peers: &[&PeerMeta], paths: &[String], all_dirs: &[&str]) -> String {
    let template = peer_group_template(peers, all_dirs);
    fill_at(&template, paths, &BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_group_formats_active_stale_and_mixed() {
        let files = vec!["f.txt".to_string()];
        let w1 = PeerMeta {
            change: "1111222233334444".into(),
            dir: Some("/wt/w1".into()),
            dir_gone: false,
            activity: PeerActivity::Active,
        };
        let w2 = PeerMeta {
            change: "5555666677778888".into(),
            dir: Some("/wt/w2".into()),
            dir_gone: false,
            activity: PeerActivity::Active,
        };
        let ended = PeerMeta {
            change: "aaaa1111bbbb2222".into(),
            dir: Some("/wt/old1".into()),
            dir_gone: false,
            activity: PeerActivity::Ended,
        };
        let quiet = PeerMeta {
            change: "cccc3333dddd4444".into(),
            dir: Some("/wt/old2".into()),
            dir_gone: false,
            activity: PeerActivity::Quiet { secs: 2400 },
        };

        let all = ["/wt/w1", "/wt/w2", "/wt/old1", "/wt/old2", "/wt/me"];
        let single_active = peer_group(&[&w1], &files, &all);
        assert_eq!(
            single_active,
            "目录 w1 也在改 `f.txt`，它还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。"
        );

        let multi_active = peer_group(&[&w1, &w2], &files, &all);
        assert_eq!(
            multi_active,
            "目录 w1、w2 也在改 `f.txt`，它们还没进主干。尽量别动同一段；对方先进主干的话，你这边要合一次。"
        );

        let only_ended = peer_group(&[&ended], &files, &all);
        assert_eq!(
            only_ended,
            "目录 old1（会话已结束）里还留着未进主干的修改，也改了 `f.txt`；它要是已经不用了，运行 `aigit close aaaa1111`。"
        );
        assert!(!only_ended.contains("也在改"));
        assert!(!only_ended.contains("abandon"));

        let multi_stale = peer_group(&[&ended, &quiet], &files, &all);
        assert_eq!(
            multi_stale,
            "目录 old1（会话已结束）、目录 old2（40 分钟没动）里还留着未进主干的修改，也改了 `f.txt`；要是已经不用了，分别运行 `aigit close aaaa1111`、`aigit close cccc3333`。"
        );
        assert!(!multi_stale.contains("也在改"));

        let mixed = peer_group(&[&w1, &ended], &files, &all);
        assert!(mixed.contains("目录 w1 也在改 `f.txt`"), "{mixed}");
        assert!(
            mixed.contains(
                "另外目录 old1（会话已结束）里还留着未进主干的修改也改了这些文件，它要是已经不用了，运行 `aigit close aaaa1111`。"
            ),
            "{mixed}"
        );

        for s in [
            &single_active,
            &multi_active,
            &only_ended,
            &multi_stale,
            &mixed,
        ] {
            for forbidden in ["改动", "版本", "队列"] {
                assert!(!s.contains(forbidden), "{forbidden} in {s}");
            }
        }
    }

    #[test]
    fn peer_group_formats_gone_and_duplicate_dir_names() {
        let files = vec!["f.txt".to_string()];
        let gone = PeerMeta {
            change: "eeee5555ffff6666".into(),
            dir: None,
            dir_gone: true,
            activity: PeerActivity::Ended,
        };
        let gone_msg = peer_group(&[&gone], &files, &["/wt/me"]);
        assert_eq!(
            gone_msg,
            "已不在的目录（eeee5555，会话已结束）里还留着未进主干的修改，也改了 `f.txt`；它要是已经不用了，运行 `aigit close eeee5555`。"
        );
        assert!(!gone_msg.contains("也在改"), "{gone_msg}");

        let dup_dirs = ["/a/work", "/b/work"];
        let dup_peer = PeerMeta {
            change: "1111222233334444".into(),
            dir: Some("/a/work".into()),
            dir_gone: false,
            activity: PeerActivity::Active,
        };
        let dup_msg = peer_group(&[&dup_peer], &files, &dup_dirs);
        assert!(dup_msg.contains("目录 /a/work 也在改 `f.txt`"), "{dup_msg}");

        for s in [&gone_msg, &dup_msg] {
            for forbidden in ["改动", "版本", "队列"] {
                assert!(!s.contains(forbidden), "{forbidden} in {s}");
            }
        }
    }
}
