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

/// 拉到服务器主干 `server` 之后：在见过的之后就记下。被退回时不动，下面
/// `carries_dropped` 再看本机带没带着退掉的提交。
pub fn note_server_main(run: &Runner, server: &str) -> Result<()> {
    match run.rev(SEEN_MAIN)? {
        Some(seen) if seen == server => Ok(()),
        Some(seen) if !run.is_ancestor(&seen, server)? => Ok(()),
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
    let out = run.git(&["merge-base", local, &seen])?;
    let base = out.text();
    if out.code == 0 && !base.is_empty() && !run.is_ancestor(&base, server)? {
        return Ok(Some(seen));
    }
    run.git_ok(&["update-ref", SEEN_MAIN, server])?;
    Ok(None)
}

/// `commit` 里不在 `main` 上、带着落地说明行的提交（提交号）。
pub fn landing_lines(run: &Runner, main: &str, commit: &str) -> Result<Vec<String>> {
    let range = format!("{main}..{commit}");
    let format = "--format=%H%x00%(trailers:only,unfold)%x1e";
    let text = run.git_ok(&["log", format, &range])?;
    let mut found = vec![];
    for record in text.split('\x1e') {
        let Some((id, trailers)) = record.trim_start().split_once('\0') else {
            continue;
        };
        let landing = trailers.lines().any(|line| {
            line.split_once(':').is_some_and(|(key, _)| {
                LANDING_KEYS
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(key.trim()))
            })
        });
        if landing {
            found.push(id.to_string());
        }
    }
    Ok(found)
}
