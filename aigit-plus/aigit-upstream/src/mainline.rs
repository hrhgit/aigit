//! 主干的两道关。
//!
//! - 服务器主干被 git 退回或改写之后，本机不把退掉的提交当成“本机 `main` 分支上
//!   的提交”再送回去：本机只保留一个引用（`refs/aigit/upstream/main`，即见过的最新
//!   服务器主干）。拉到新服务器主干但不包含旧引用、且本机主干仍带着被退掉的提交时，
//!   先落盘 `rewound` 警报再推进引用，不送也不跟。
//! - 落地只由服务器的队列产生：并进服务器主干的提交不能带落地的说明行。这一道
//!   是内核的 `advance` 查的（`docs/core/main-branch.md`），服务器的 `main_in` 用它。

use crate::Result;
use crate::link::answer;
use crate::local::{DivergenceKind, State};
use crate::machine::Machine;
use crate::reaction::{self, Reaction};
use crate::run::Runner;
use crate::up::UPSTREAM_MAIN;
use serde_json::Value;

/// 统一给出“用 `aigit upstream reset` 把本机主干对齐到服务器主干”的提示（5 处共用）。
pub fn reset_hint() -> String {
    format!("运行 aigit upstream reset（一次把本机 main 和主干对齐到 {UPSTREAM_MAIN}）")
}

/// 错误码是否属于主干分叉类（服务器 `apart:<机器>` 与客户端分叉警报共用 `reaction::classify` 一份清单）。
pub fn is_divergence_error(code: &str) -> bool {
    matches!(reaction::classify(code), Reaction::Divergence(_))
}

/// 处理本机中心 `op:"advance"` 的失败回答（`up::take_resolved_merge` 与 `down::follow_main` 共用）：
/// 一律按 `reaction::classify` 走：
/// - `Offline`：向上返回原错误，中止本轮按掉线处理；
/// - `Transient`：不记警报，返回 `Ok(false)`，下一轮再来；
/// - `Divergence(kind)`：按对应种类记客户端唯一分叉警报格，返回 `Ok(false)`；
/// - `SameNameAlarm` / `SyncAlarm`：记对应警报并向上返回错误（避免同步末尾按成功自动清掉）。
pub(crate) fn handle_local_advance_error(m: &Machine, said: &Value, context: &str) -> Result<bool> {
    let Err((raw_code, msg)) = answer(said) else {
        return Ok(true);
    };
    let code = if raw_code.is_empty() {
        "server".to_string()
    } else {
        raw_code
    };
    let now = aigit_plugin_kit::now();
    match reaction::classify(&code) {
        Reaction::Offline => crate::up::report_error(said),
        Reaction::Transient => Ok(false),
        Reaction::Divergence(kind) => {
            let text = format!("{context}（{code}）：{msg}");
            m.state.set_divergence(kind, &text, now)?;
            Ok(false)
        }
        Reaction::SameNameAlarm => {
            let detail = if msg.is_empty() {
                context.to_string()
            } else {
                format!("{context}：{msg}")
            };
            m.state.alarm(&code, &detail, now)?;
            Err(crate::Error::new(code, detail))
        }
        Reaction::SyncAlarm => {
            let detail = if msg.is_empty() {
                context.to_string()
            } else {
                format!("{context}：{msg}")
            };
            let text = reaction::sync_alarm_text(&code, &detail);
            m.state.alarm("sync", &text, now)?;
            Err(crate::Error::new(code, detail))
        }
    }
}

/// `commit` 是否带着 `dropped_tip` 上已有、但当前主干 `server` 上已经没有的提交。
/// 用 `git merge-base --all` 检查全部极大公共祖先，覆盖多父合并（criss-cross merge）情形。
/// 退出码 1 表示无共同祖先（合法 `false`）；其他非 0 退出码（缺对象/仓库损坏）向上报错。
pub fn carries_from(run: &Runner, commit: &str, dropped_tip: &str, server: &str) -> Result<bool> {
    let out = run.git(&["merge-base", "--all", commit, dropped_tip])?;
    match out.code {
        0 => {}
        1 => return Ok(false),
        _ => {
            return crate::err(
                "git",
                format!("git merge-base --all 失败：{}", out.stderr.trim()),
            );
        }
    }
    let text = out.text();
    for base in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if !run.is_ancestor(base, server)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 记下客户端 `rewound` 警报（在推进 `UPSTREAM_MAIN` 之前落盘，扛住崩溃）。
pub fn alarm_rewound(state: &State, seen: &str, server: &str, local: &str) -> Result<()> {
    let short = aigit_plugin_kit::short_id;
    let text = format!(
        "服务器主干从 {} 退回到了 {}，本机主干 {} 还带着退掉的提交：本机主干先不送也不跟。\
         要跟服务器：{}",
        short(seen),
        short(server),
        short(local),
        reset_hint()
    );
    state.set_divergence(DivergenceKind::Rewound, &text, aigit_plugin_kit::now())
}

/// 唯一清除客户端分叉警报的条件判定：本机主干已是服务器主干的祖先（含相等、跟上或 `main_in` 并入）。
pub fn clear_divergence_if_ancestor(
    run: &Runner,
    state: &State,
    local: &str,
    server: &str,
) -> Result<bool> {
    if local == server || run.is_ancestor(local, server)? {
        state.clear_divergence()?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::carries_from;
    use crate::run::Runner;

    // M10：criss-cross 合并图有两个极大共同祖先 X、Y；无论服务器退掉哪一个（server=Y 或 server=X），
    // `carries_from` 用 `git merge-base --all` 都必须识别出带着被退掉的提交，不能漏判；
    // 遇到不存在的对象时必须返回 Err，不吞成 false。
    #[test]
    fn carries_from_detects_criss_cross_merge_and_propagates_git_errors() {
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

        let bases = run
            .git_ok(&["merge-base", "--all", &m_local, &m_seen])
            .unwrap();
        assert_eq!(bases.lines().count(), 2, "应构造出双 merge-base：{bases}");

        // 方向 1：服务器退回 Y（丢掉 X）。
        assert!(
            carries_from(&run, &m_local, &m_seen, &y).unwrap(),
            "server=Y 时必须认出带着被退掉的 X"
        );
        // 方向 2：服务器退回 X（丢掉 Y）。
        assert!(
            carries_from(&run, &m_local, &m_seen, &x).unwrap(),
            "server=X 时必须认出带着被退掉的 Y"
        );
        // 缺对象时必须向上报错。
        assert!(
            carries_from(
                &run,
                "1111111111111111111111111111111111111111",
                &m_seen,
                &x
            )
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
