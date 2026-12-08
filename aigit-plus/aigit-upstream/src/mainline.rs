//! 主干的两道关。
//!
//! - 服务器主干被 git 退回或改写之后，本机不把退掉的提交当成“本机 `main` 分支上
//!   的提交”再送回去：本机记着见过的服务器主干（只往前移），本机主干还带着
//!   服务器上已经没有的、见过的提交时，报警 `rewound`，不送也不跟。
//! - 落地只由服务器的队列产生：并进服务器主干的提交不能带落地的说明行
//!   （`Aigit-Change`、`Aigit-Version`、`Aigit-Revert`、`Aigit-Rollback`）。带着的
//!   一律不收：本机中心自己落了地（`aigit.preLand` 没配好）、或者有人在 git 提交里
//!   手写了这几行，都会这样。

use crate::Result;
use crate::run::Runner;

/// 见过的服务器主干，只往前移。
pub const SEEN_MAIN: &str = "refs/aigit/upstream/seen";

/// 内核认作落地、撤回、退回的说明行。
const LANDING_KEYS: [&str; 4] = [
    "Aigit-Change",
    "Aigit-Version",
    "Aigit-Revert",
    "Aigit-Rollback",
];

/// `commit` 是否带着 `dropped_tip` 上已有、但当前主干 `server` 上已经没有的提交。
/// 用 `git merge-base --all` 检查全部极大公共祖先，覆盖多父合并（criss-cross merge）情形。
pub fn carries_from(run: &Runner, commit: &str, dropped_tip: &str, server: &str) -> Result<bool> {
    let out = run.git(&["merge-base", "--all", commit, dropped_tip])?;
    if out.code != 0 {
        return Ok(false);
    }
    let text = out.text();
    for base in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if !run.is_ancestor(base, server)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 拉到服务器主干 `server` 之后更新 `SEEN_MAIN`：
/// - 首次见、或 `server` 包含 `seen`：移到 `server`；
/// - 服务器被退回或改写（`seen` 不在 `server` 历史里）：本机主干没带着退掉的提交时，
///   照 `gaps.md` 第 9 条直接接受退回后的主干并移 `SEEN_MAIN`（避免二次退回失效）；
///   本机主干还带着退掉的提交时保持 `seen` 不动，交给 `carries_dropped` 报警并拦截推送。
pub fn note_server_main(run: &Runner, server: &str) -> Result<()> {
    match run.rev(SEEN_MAIN)? {
        Some(seen) if seen == server => Ok(()),
        Some(seen) if !run.is_ancestor(&seen, server)? => {
            if let Some(local) = run.rev(aigit_plugin_kit::git::MAIN_REF)?
                && carries_from(run, &local, &seen, server)?
            {
                return Ok(());
            }
            run.git_ok(&["update-ref", SEEN_MAIN, server]).map(|_| ())
        }
        _ => run.git_ok(&["update-ref", SEEN_MAIN, server]).map(|_| ()),
    }
}

/// 本机主干 `local` 还带着服务器主干 `server` 上已经没有的、见过的提交：给出
/// 见过的那个服务器主干。没带着（或者服务器没退回）时是 `None`，这时服务器
/// 退回后的主干就算见过了。
pub fn carries_dropped(run: &Runner, local: &str, server: &str) -> Result<Option<String>> {
    let Some(seen) = run.rev(SEEN_MAIN)? else {
        return Ok(None);
    };
    if run.is_ancestor(&seen, server)? {
        return Ok(None);
    }
    if carries_from(run, local, &seen, server)? {
        return Ok(Some(seen));
    }
    run.git_ok(&["update-ref", SEEN_MAIN, server])?;
    Ok(None)
}

/// `commit` 里不在 `main` 上、带着落地说明行的提交（提交号）。
///
/// 照内核 `crates/aigit-core/src/git/mod.rs::trailers` 的口径读原始提交说明（`%B`）的
/// 最后一段，不依赖 `git %(trailers)` 的启发式（单段说明或混有普通文字的末段会被
/// `%(trailers)` 略过，但内核仍会认作落地）。
pub fn landing_lines(run: &Runner, main: &str, commit: &str) -> Result<Vec<String>> {
    let range = format!("{main}..{commit}");
    let out = run.git(&["log", "-z", "--format=%H%n%B", &range])?;
    let out = out.checked(|| format!("git log -z --format=%H%n%B {range}"))?;
    let mut found = vec![];
    for record in out.records() {
        let Some((id, body)) = record.split_once('\n') else {
            continue;
        };
        if has_landing_trailer(body) {
            found.push(id.trim().to_string());
        }
    }
    Ok(found)
}

/// 提交说明最后一段里有没有内核认作落地、撤回、退回的说明行。
pub(crate) fn has_landing_trailer(message: &str) -> bool {
    let lines: Vec<&str> = message.trim_end().lines().collect();
    let start = lines
        .iter()
        .rposition(|l| l.trim().is_empty())
        .map_or(0, |blank| blank + 1);
    lines[start..].iter().any(|line| {
        line.split_once(':').is_some_and(|(key, _)| {
            LANDING_KEYS
                .iter()
                .any(|k| k.eq_ignore_ascii_case(key.trim()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::has_landing_trailer;

    #[test]
    fn landing_trailer_catches_single_and_mixed_paragraphs() {
        assert!(has_landing_trailer(
            "single paragraph\nAigit-Change: 0123456789abcdef\nAigit-Version: 0123456789abcdef"
        ));
        assert!(has_landing_trailer(
            "subject\n\nline 1\nline 2\nline 3\nline 4\nAigit-Revert: 0123456789abcdef\n"
        ));
        assert!(has_landing_trailer(
            "subject\n\naigit-rollback: 0123456789abcdef"
        ));
        assert!(!has_landing_trailer(
            "subject\n\nAigit-Version: quoted above\n\nnormal last paragraph\n"
        ));
        assert!(!has_landing_trailer("normal commit message\n"));
    }
}
