//! 主干的两道关。
//!
//! - 服务器主干被 git 退回或改写之后，本机不把退掉的提交当成“本机 `main` 分支上
//!   的提交”再送回去：本机记着见过的服务器主干（只往前移），本机主干还带着
//!   服务器上已经没有的、见过的提交时，报警 `rewound`，不送也不跟。
//! - 落地只由服务器的队列产生：并进服务器主干的提交不能带落地的说明行。这一道
//!   是内核的 `advance` 查的（`docs/core/main-branch.md`），服务器的 `main_in` 用它。

use crate::Result;
use crate::run::Runner;

/// 见过的服务器主干，只往前移。
pub const SEEN_MAIN: &str = "refs/aigit/upstream/seen";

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
/// - 首次见、或 `server` 包含 `seen` 且（若有 `prev_upstream`）未丢弃本机仍带着的提交：移到 `server`；
/// - 服务器被退回或改写时，用 `{SEEN_MAIN, prev_upstream}` 共同核对本机主干是否带着被退掉的提交：
///   - 若 `SEEN_MAIN` 上有本机仍带着且已被退掉的提交，保持 `SEEN_MAIN` 不动；
///   - 否则若 `prev_upstream` 上有本机仍带着且已被退掉的提交（例如人刚手工 `git reset` 到旧
///     `UPSTREAM_MAIN` 后到下次同步之间服务器又退回一次），把 `SEEN_MAIN` 记成 `prev_upstream`；
///   - 两者都不带着被退掉的提交时，直接接受退回后的主干并把 `SEEN_MAIN` 移到 `server`。
pub fn note_server_main(run: &Runner, server: &str, prev_upstream: Option<&str>) -> Result<()> {
    let local = run.rev(aigit_plugin_kit::git::MAIN_REF)?;
    let seen = run.rev(SEEN_MAIN)?;
    if let Some(seen) = seen.as_deref()
        && seen != server
        && !run.is_ancestor(seen, server)?
        && local
            .as_deref()
            .is_some_and(|l| carries_from(run, l, seen, server).unwrap_or(false))
    {
        return Ok(());
    }
    if let Some(prev) = prev_upstream.filter(|p| !p.is_empty() && *p != server)
        && !run.is_ancestor(prev, server)?
        && let Some(l) = local.as_deref()
        && carries_from(run, l, prev, server)?
    {
        return run.git_ok(&["update-ref", SEEN_MAIN, prev]).map(|_| ());
    }
    if seen.as_deref() == Some(server) {
        return Ok(());
    }
    run.git_ok(&["update-ref", SEEN_MAIN, server]).map(|_| ())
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

#[cfg(test)]
mod tests {
    use super::{SEEN_MAIN, carries_dropped};
    use crate::run::Runner;

    // M10：criss-cross 合并图有两个极大共同祖先 X、Y；无论服务器退掉哪一个（server=Y 或 server=X），
    // `carries_dropped` 用 `git merge-base --all` 都必须识别出带着被退掉的提交，不能漏判。
    #[test]
    fn carries_dropped_detects_criss_cross_merge_in_both_directions() {
        let dir = std::env::temp_dir().join(format!(
            "aigit-up-m10-{}-{}",
            std::process::id(),
            aigit_plugin_kit::now()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut run = Runner::new(&dir);
        for (k, v) in [
            ("GIT_AUTHOR_NAME", "tester"),
            ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
            ("GIT_COMMITTER_NAME", "tester"),
            ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
        ] {
            run.envs.push((k.into(), v.into()));
        }
        run.git_ok(&["init", "-q", "-b", "main"]).unwrap();
        let make = |name: &str, content: &str, parents: &[&str]| -> String {
            let blob = {
                let mut cmd = aigit_plugin_kit::git::command(&dir);
                cmd.args(["hash-object", "-w", "--stdin"]);
                aigit_plugin_kit::git::output(&mut cmd, Some(content.as_bytes()))
                    .unwrap()
                    .text()
            };
            let tree_in = format!("100644 blob {blob}\t{name}\n");
            let tree = {
                let mut cmd = aigit_plugin_kit::git::command(&dir);
                cmd.args(["mktree"]);
                aigit_plugin_kit::git::output(&mut cmd, Some(tree_in.as_bytes()))
                    .unwrap()
                    .text()
            };
            let mut args = vec!["commit-tree", &tree, "-m", name];
            for p in parents {
                args.push("-p");
                args.push(p);
            }
            run.git_ok(&args).unwrap()
        };
        let s0 = make("s0", "0\n", &[]);
        let x = make("x", "x\n", &[&s0]);
        let y = make("y", "y\n", &[&s0]);
        let m_local = make("m_local", "xy\n", &[&x, &y]);
        let m_seen = make("m_seen", "yx\n", &[&y, &x]);

        // 验证确实存在两个极大共同祖先。
        let bases = run
            .git_ok(&["merge-base", "--all", &m_local, &m_seen])
            .unwrap();
        assert_eq!(bases.lines().count(), 2, "应构造出双 merge-base：{bases}");

        // 方向 1：服务器退回 Y（丢掉 X）。
        run.git_ok(&["update-ref", SEEN_MAIN, &m_seen]).unwrap();
        assert_eq!(
            carries_dropped(&run, &m_local, &y).unwrap().as_deref(),
            Some(m_seen.as_str()),
            "server=Y 时必须认出带着被退掉的 X"
        );
        assert_eq!(
            run.rev(SEEN_MAIN).unwrap().as_deref(),
            Some(m_seen.as_str())
        );

        // 方向 2：服务器退回 X（丢掉 Y）。
        run.git_ok(&["update-ref", SEEN_MAIN, &m_seen]).unwrap();
        assert_eq!(
            carries_dropped(&run, &m_local, &x).unwrap().as_deref(),
            Some(m_seen.as_str()),
            "server=X 时必须认出带着被退掉的 Y"
        );
        assert_eq!(
            run.rev(SEEN_MAIN).unwrap().as_deref(),
            Some(m_seen.as_str())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
