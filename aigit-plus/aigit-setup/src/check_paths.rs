//! `--check` 里核对生成物路径：`info/exclude` 标记块是否和路径计划一致（同 `setup` 的判断），
//! 以及哪些宿主文件没被生成物清单认领（只列路径和原因，不读出内容）。

use crate::Result;
use crate::config::ResolvedConfig;
use crate::exclude;
use crate::generated;
use crate::hosts::HostReport;
use crate::owned::{self, Claims};
use crate::owned_step;
use crate::repo::RepoContext;
use serde::Serialize;
use std::path::PathBuf;

/// `--check` 的 `exclude` 字段。
#[derive(Debug, Clone, Serialize)]
pub struct ExcludeCheck {
    pub ok: bool,
    /// 按路径计划应有的块内容。
    pub expected: Vec<String>,
    /// 其中为保护已有文件而留的精确行。
    pub protect: Vec<String>,
    /// 盘点不了而保持原规则的原因。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<String>,
}

/// 没被认领的宿主文件（`--check` 的 `unclaimed` 字段）。
#[derive(Debug, Clone, Serialize)]
pub struct UnclaimedFile {
    pub dir: String,
    pub path: String,
    pub why: &'static str,
}

/// 核对结果：`exclude` 不一致记进 `problems`；未认领文件与过期清单只记进 `notices`。
pub struct PathCheck {
    pub exclude: Option<ExcludeCheck>,
    pub unclaimed: Vec<UnclaimedFile>,
}

pub fn check_paths(
    ctx: &RepoContext,
    resolved: &ResolvedConfig,
    scan: &[HostReport],
    workdirs: &[PathBuf],
    problems: &mut Vec<String>,
    notices: &mut Vec<String>,
) -> Result<PathCheck> {
    let Some(git) = ctx.git.as_ref().filter(|_| !ctx.bare) else {
        return Ok(PathCheck {
            exclude: None,
            unclaimed: Vec::new(),
        });
    };
    let roots = generated::project_roots(ctx, &resolved.plugins, scan, workdirs);
    let plan = exclude::plan(git, ctx.project_dir(), &roots)?;
    if !plan.up_to_date {
        problems.push(format!(
            "info/exclude 与安装路径不一致（应为：{}），运行 aigit setup 更新",
            if plan.lines.is_empty() {
                "无".to_string()
            } else {
                plan.lines.join("、")
            }
        ));
    }
    if let Some(note) = plan.note() {
        notices.push(note);
    }
    let claims: Vec<Claims> = workdirs.iter().map(|d| owned::compute(d)).collect();
    if claims.iter().any(|c| c.changed) {
        notices.push("生成物清单里有和盘上不再相符的条目，运行 aigit setup 去掉（不相符的文件 aigit disk prune 一律保留）".into());
    }
    if let Some(note) = owned_step::unclaimed_note(workdirs, &claims) {
        notices.push(note);
    }
    let unclaimed = workdirs
        .iter()
        .zip(&claims)
        .flat_map(|(d, c)| {
            c.unclaimed.iter().map(move |u| UnclaimedFile {
                dir: d.display().to_string(),
                path: u.path.clone(),
                why: u.why,
            })
        })
        .collect();
    Ok(PathCheck {
        exclude: Some(ExcludeCheck {
            ok: plan.up_to_date,
            expected: plan.lines,
            protect: plan.protect,
            held: plan.held,
        }),
        unclaimed,
    })
}
