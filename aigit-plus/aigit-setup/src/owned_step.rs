//! `owned` 步骤：装卸宿主前核对各工作目录的生成物清单，去掉不再相符的条目（预演只算不写，
//! 实跑按当时的盘面重算）。默认不补认领；带 `--repair` 时可把未跟踪的纯插件生成物补记进清单。
//! 没被认领的宿主文件（安装前就有的、改过的、软链接、别的生成者记的）在附注里逐个列出路径和原因，不带内容。

use crate::Result;
use crate::hosts;
use crate::owned::{self, Claims};
use crate::plan::{Action, PlannedStep};
use crate::steps::{StepRecord, StepStatus};
use aigit_plugin_kit::owned::manifest_path;
use std::path::PathBuf;

const COMMAND: &str = "核对各工作目录里本程序生成的文件（生成物清单）";
const REPAIR_COMMAND: &str = "核对并修复各工作目录的生成物清单（--repair）";

/// 规划 `owned` 步骤；没有任何宿主文件、清单也不用改时不出这一步。
pub(crate) fn make_owned_step(workdirs: &[PathBuf], repair: bool) -> Result<Option<PlannedStep>> {
    let Some(record) = plan_record(workdirs, repair)? else {
        return Ok(None);
    };
    Ok(Some(PlannedStep {
        action: (record.status == StepStatus::Planned).then(|| Action::RefreshOwned {
            dirs: workdirs.to_vec(),
            repair,
        }),
        record,
        disclose_global: false,
    }))
}

pub(crate) fn plan_record(workdirs: &[PathBuf], repair: bool) -> Result<Option<StepRecord>> {
    if workdirs.is_empty() {
        return Ok(None);
    }
    let claims: Vec<Claims> = workdirs.iter().map(|d| owned::compute(d)).collect();
    let adoptable: Vec<Vec<(String, String)>> = if repair {
        workdirs
            .iter()
            .map(|d| owned::plan_repair(d))
            .collect::<Result<Vec<_>>>()?
    } else {
        vec![Vec::new(); workdirs.len()]
    };
    let changed: Vec<&PathBuf> = workdirs
        .iter()
        .enumerate()
        .filter(|(i, _)| claims[*i].changed || !adoptable[*i].is_empty())
        .map(|(_, d)| d)
        .collect();
    let anything = claims
        .iter()
        .any(|c| !c.files.is_empty() || !c.unclaimed.is_empty());
    if changed.is_empty() && !anything {
        return Ok(None);
    }
    let cmd = if repair { REPAIR_COMMAND } else { COMMAND };
    let note = combine_notes(
        adopt_note(workdirs, &adoptable, true),
        unclaimed_note(workdirs, &claims),
    );
    if changed.is_empty() {
        let rec = StepRecord::simple("owned", "owned", "generated-owned", StepStatus::Skip, cmd)
            .with_note(Some(note.unwrap_or_else(|| "清单已是最新，跳过".into())));
        return Ok(Some(rec));
    }
    let affects = changed
        .iter()
        .filter_map(|d| manifest_path(d).ok())
        .map(|p| p.display().to_string())
        .collect();
    let rec = StepRecord::simple(
        "owned",
        "owned",
        "generated-owned",
        StepStatus::Planned,
        cmd,
    )
    .with_affects(affects)
    .with_note(note);
    Ok(Some(rec))
}

/// 执行：按当时的盘面核对并写回各目录清单；`repair` 为真时顺带补认领纯插件文件。
pub(crate) fn run(dirs: &[PathBuf], repair: bool) -> Result<(bool, Option<String>)> {
    let mut changed = false;
    let mut all = Vec::with_capacity(dirs.len());
    let mut adopted = Vec::with_capacity(dirs.len());
    for dir in dirs {
        if repair {
            let (c, list) = owned::repair(dir)?;
            changed |= c.changed;
            all.push(c);
            adopted.push(list.into_iter().map(|r| (r, String::new())).collect());
        } else {
            let c = owned::refresh(dir)?;
            changed |= c.changed;
            all.push(c);
            adopted.push(Vec::new());
        }
    }
    let note = combine_notes(
        adopt_note(dirs, &adopted, false),
        unclaimed_note(dirs, &all),
    );
    Ok((changed, note))
}

/// 给人看的附注：哪些宿主文件没被认领、为什么（卸载和回收都不会删它们）。
pub(crate) fn unclaimed_note(dirs: &[PathBuf], claims: &[Claims]) -> Option<String> {
    let labels = hosts::dir_labels(dirs);
    let mut parts = Vec::new();
    for (label, claim) in labels.iter().zip(claims) {
        for u in &claim.unclaimed {
            parts.push(format!("{label}:{}（{}）", u.path, why_label(u.why)));
        }
    }
    (!parts.is_empty()).then(|| {
        format!(
            "这些文件没有本程序从零创建的依据，卸载和回收都不会删（若确为纯插件配置可用 aigit setup --repair 补认领）：{}",
            parts.join("、")
        )
    })
}

fn adopt_note(
    dirs: &[PathBuf],
    adopted: &[Vec<(String, String)>],
    preview: bool,
) -> Option<String> {
    let labels = hosts::dir_labels(dirs);
    let mut parts = Vec::new();
    for (label, list) in labels.iter().zip(adopted) {
        for (rel, _) in list {
            parts.push(format!("{label}:{rel}"));
        }
    }
    (!parts.is_empty()).then(|| {
        let verb = if preview {
            "将补认领"
        } else {
            "已补认领"
        };
        format!("{verb}纯插件生成物：{}", parts.join("、"))
    })
}

fn combine_notes(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(format!("{x}；{y}")),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn why_label(why: &str) -> &'static str {
    match why {
        "changed" => "装好后被改过",
        "not_file" => "不是普通文件或路径经过软链接",
        "other_owner" => "由别的程序登记",
        _ => "安装前就有或没有安装记录",
    }
}
