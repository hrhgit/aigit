//! Git-style messaging and command suggestions when `aigit <name>` matches
//! neither a built-in subcommand nor an installed `aigit-<name>` plugin.
use super::exec::{InfraKind, Missing};
use super::locate;
use aigit_core::git::Git;
use std::collections::HashSet;
use std::ffi::OsString;

const BUILTINS: &[&str] = &[
    "init", "connect", "sync", "merge", "land", "revert", "status", "new", "close", "abandon",
    "publish", "events", "ls", "show", "queue", "dirs", "hold", "plugin", "request", "help",
];

const KNOWN_PLUGINS: &[&str] = &[
    "agent",
    "bigfile",
    "board",
    "card",
    "crosscheck",
    "daemon",
    "disk",
    "dispatch",
    "files",
    "github",
    "graph",
    "issue",
    "line",
    "logs",
    "mergedriver",
    "message",
    "multi",
    "parallel",
    "park",
    "platform",
    "readfs",
    "review",
    "run",
    "server",
    "settings",
    "setup",
    "site",
    "test",
    "versions",
    "web",
];

const PLUGIN_SUBCOMMANDS: &[&str] = &[
    "install",
    "uninstall",
    "status",
    "on-event",
    "pre-land",
    "run",
];

fn common_command_hint(name: &str) -> Option<&'static str> {
    match name {
        "log" | "history" => Some("想看历史可以用 git log、aigit events 或 aigit ls --all"),
        "diff" => Some("想看改动内容可以用 git diff"),
        "commit" | "ci" => Some("想提交可以用 git commit，落地到主干用 aigit land"),
        "push" => Some("落地到主干用 aigit land（推送远端用 git push）"),
        "pull" | "fetch" | "update" => Some("把主干新内容并进来用 aigit sync"),
        "checkout" | "switch" | "branch" => {
            Some("新建或接入工作目录用 aigit connect，切换分支用 git switch")
        }
        "reset" => Some("放弃当前目录改动用 aigit abandon，撤回主干落地用 aigit revert"),
        "rollback" | "undo" => Some("撤回落地或退回主干用 aigit revert"),
        "list" => Some("列出改动用 aigit ls，列出工作目录用 aigit dirs"),
        "st" => Some("查看状态用 aigit status"),
        _ => None,
    }
}

/// Damerau-Levenshtein distance for short ASCII command names.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut d = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[m][n]
}

fn similar_commands(name: &str, extras: &[String]) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let max_dist = if lower.len() <= 3 { 1 } else { 2 };
    let mut scored: Vec<(usize, String)> = Vec::new();
    for cand in BUILTINS
        .iter()
        .copied()
        .chain(extras.iter().map(String::as_str))
    {
        if cand == "help" {
            continue;
        }
        let dist = edit_distance(&lower, cand);
        let prefix = lower.len() >= 2 && cand.starts_with(&lower);
        if dist <= max_dist || prefix {
            let score = if prefix { dist.min(1) } else { dist };
            scored.push((score, cand.to_string()));
        }
    }
    scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.dedup_by(|a, b| a.1 == b.1);
    let Some(best) = scored.first().map(|(s, _)| *s) else {
        return vec![];
    };
    scored
        .into_iter()
        .filter(|(s, _)| *s <= best)
        .take(5)
        .map(|(_, c)| c)
        .collect()
}

fn is_registered_plugin(git: Option<&Git>, name: &str) -> bool {
    let Some(git) = git else {
        return false;
    };
    let point_keys = [
        super::pre_land::KEY,
        super::events::KEY,
        crate::plugin_status::KEY,
    ];
    if point_keys.iter().any(|k| {
        git.config_all(k)
            .is_ok_and(|vals| vals.iter().any(|v| v == name))
    }) {
        return true;
    }
    git.config(&locate::program_key(name))
        .ok()
        .flatten()
        .is_some()
}

fn has_plugin_path_configured(git: Option<&Git>) -> bool {
    git.is_some_and(|g| {
        g.config_all(locate::PLUGIN_PATH_KEY)
            .is_ok_and(|vals| vals.iter().any(|v| !v.trim().is_empty()))
    })
}

fn looks_like_plugin(
    git: Option<&Git>,
    name: &str,
    args: &[OsString],
    why: &Missing,
    has_command_hint: bool,
    has_similar: bool,
) -> bool {
    if why.kind != InfraKind::NotFound || why.configured {
        return true;
    }
    if is_registered_plugin(git, name) || KNOWN_PLUGINS.contains(&name) {
        return true;
    }
    if has_command_hint || has_similar {
        return false;
    }
    let plugin_sub = args
        .iter()
        .skip(1)
        .filter_map(|a| a.to_str())
        .find(|s| !s.starts_with('-'))
        .is_some_and(|s| PLUGIN_SUBCOMMANDS.contains(&s));
    plugin_sub || has_plugin_path_configured(git)
}

/// Format a git-style unknown-command message, suggesting related or similar
/// commands and only mentioning `aigit.pluginPath` when the call genuinely
/// looks like invoking an external plugin.
pub(super) fn format_missing_command(
    git: Option<&Git>,
    name: &str,
    args: &[OsString],
    why: &Missing,
) -> String {
    let builtins: HashSet<&str> = BUILTINS.iter().copied().collect();
    let installed = locate::discover_external_commands(git, &builtins);
    let hint = common_command_hint(name);
    let similar = if hint.is_some() {
        Vec::new()
    } else {
        similar_commands(name, &installed)
    };
    let mut lines = vec![format!("'{name}' 不是 aigit 的命令，见 aigit --help。")];
    if let Some(h) = hint {
        lines.push(format!("{h}。"));
    } else if !similar.is_empty() {
        lines.push(format!("最相近的命令：{}", similar.join("、")));
    }
    if looks_like_plugin(git, name, args, why, hint.is_some(), !similar.is_empty()) {
        lines.push(format!("若要运行外部插件：{}", why.message));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::{common_command_hint, edit_distance, format_missing_command, similar_commands};
    use crate::plugin::exec::{InfraKind, Missing};
    use std::ffi::OsString;

    fn missing(name: &str) -> Missing {
        Missing {
            kind: InfraKind::NotFound,
            configured: false,
            message: format!(
                "没有找到程序 aigit-{name}；若它不在 PATH 里，可把所在目录加进 aigit.pluginPath：git config --add aigit.pluginPath <目录>"
            ),
        }
    }

    #[test]
    fn unknown_command_suggests_git_or_similar_and_gates_plugin_path_hint() {
        assert_eq!(edit_distance("statu", "status"), 1);
        assert_eq!(edit_distance("lnad", "land"), 1);
        assert!(common_command_hint("log").unwrap().contains("git log"));
        assert_eq!(similar_commands("statu", &[]), vec!["status"]);
        assert_eq!(similar_commands("lnad", &[]), vec!["land"]);

        // `aigit log`: points to git log / events / ls --all, NO pluginPath noise.
        let log_msg =
            format_missing_command(None, "log", &[OsString::from("log")], &missing("log"));
        assert!(
            log_msg.contains("'log' 不是 aigit 的命令，见 aigit --help"),
            "{log_msg}"
        );
        assert!(
            log_msg.contains("git log")
                && log_msg.contains("aigit events")
                && log_msg.contains("aigit ls --all"),
            "{log_msg}"
        );
        assert!(!log_msg.contains("pluginPath"), "{log_msg}");

        // Typo `aigit statu`: suggests `status`, NO pluginPath noise.
        let typo_msg =
            format_missing_command(None, "statu", &[OsString::from("statu")], &missing("statu"));
        assert!(typo_msg.contains("最相近的命令：status"), "{typo_msg}");
        assert!(!typo_msg.contains("pluginPath"), "{typo_msg}");

        // Known plugin `aigit test status` missing from PATH: mentions pluginPath.
        let plug_msg = format_missing_command(
            None,
            "test",
            &[OsString::from("test"), OsString::from("status")],
            &missing("test"),
        );
        assert!(
            plug_msg.contains("没有找到程序 aigit-test") && plug_msg.contains("aigit.pluginPath"),
            "{plug_msg}"
        );
    }
}
