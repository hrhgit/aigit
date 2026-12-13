//! `owned` 步骤：装好宿主后核对各工作目录的生成物清单，去掉不再相符的条目（预演只算不写，
//! 实跑按当时的盘面重算）。认领只在宿主安装当刻发生（`crate::owned::baseline`），这一步从不补认领。
//! 没被认领的宿主文件（安装前就有的、改过的、软链接、别的生成者记的）在附注里逐个列出路径和原因，不带内容。

use crate::Result;
use crate::hosts;
use crate::owned::{self, Claims};
use crate::plan::{Action, PlannedStep};
use crate::steps::{StepRecord, StepStatus};
use aigit_plugin_kit::owned::manifest_path;
use std::path::PathBuf;

const COMMAND: &str = "核对各工作目录里本程序生成的文件（生成物清单）";

/// 规划 `owned` 步骤；没有任何宿主文件、清单也不用改且不装宿主时不出这一步。
pub(crate) fn make_owned_step(workdirs: &[PathBuf], installing: bool) -> Option<PlannedStep> {
    let record = plan_record(workdirs, installing)?;
    Some(PlannedStep {
        action: (record.status == StepStatus::Planned)
            .then(|| Action::RefreshOwned(workdirs.to_vec())),
        record,
        disclose_global: false,
    })
}

pub(crate) fn plan_record(workdirs: &[PathBuf], installing: bool) -> Option<StepRecord> {
    if workdirs.is_empty() {
        return None;
    }
    let claims: Vec<Claims> = workdirs.iter().map(|d| owned::compute(d)).collect();
    let changed: Vec<&PathBuf> = workdirs
        .iter()
        .zip(&claims)
        .filter(|(_, c)| c.changed)
        .map(|(d, _)| d)
        .collect();
    let anything = claims
        .iter()
        .any(|c| !c.files.is_empty() || !c.unclaimed.is_empty());
    if !installing && changed.is_empty() && !anything {
        return None;
    }
    let note = unclaimed_note(workdirs, &claims);
    if !installing && changed.is_empty() {
        let rec = StepRecord::simple(
            "owned",
            "owned",
            "generated-owned",
            StepStatus::Skip,
            COMMAND,
        )
        .with_note(Some(note.unwrap_or_else(|| "清单已是最新，跳过".into())));
        return Some(rec);
    }
    let targets: Vec<&PathBuf> = if installing {
        workdirs.iter().collect()
    } else {
        changed
    };
    let affects = targets
        .iter()
        .filter_map(|d| manifest_path(d).ok())
        .map(|p| p.display().to_string())
        .collect();
    let rec = StepRecord::simple(
        "owned",
        "owned",
        "generated-owned",
        StepStatus::Planned,
        COMMAND,
    )
    .with_affects(affects)
    .with_note(note);
    Some(rec)
}

/// 执行：按当时的盘面核对并写回各目录清单（只去掉不再相符的条目）。
pub(crate) fn run(dirs: &[PathBuf]) -> Result<(bool, Option<String>)> {
    let mut changed = false;
    let mut all = Vec::with_capacity(dirs.len());
    for dir in dirs {
        let c = owned::refresh(dir)?;
        changed |= c.changed;
        all.push(c);
    }
    Ok((changed, unclaimed_note(dirs, &all)))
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
            "这些文件没有本程序从零创建的依据，卸载和回收都不会删：{}",
            parts.join("、")
        )
    })
}

fn why_label(why: &str) -> &'static str {
    match why {
        "changed" => "装好后被改过",
        "not_file" => "不是普通文件或路径经过软链接",
        "other_owner" => "由别的程序登记",
        "unverified_source" => "无法核实生成物来源",
        _ => "安装前就有或没有安装记录",
    }
}
