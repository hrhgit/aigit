//! 哪些本机版本需要共享。`aigit-multi` 负责保留引用、排序和发送。
use aigit_multi_kit::{
    CenterConn, Repo, is_own_change,
    landed::{self, LandedQuery},
    manifest::{ChangeEntry, ManifestDir},
    refs,
    versions::Offer,
};
use aigit_plugin_kit::Result;
use serde_json::Value;
use std::collections::BTreeMap;

pub fn collect(repo: &Repo, center: &mut CenterConn, query: &LandedQuery<'_>) -> Result<Offer> {
    let (_, _, open) = center.open_changes(&["dir"], false)?;
    let changes = build_open_changes(&open, query.self_machine);
    let landed = landed::compute(repo, center, query)?.entries;
    let pins = repo
        .list_refs(refs::DRAFT_PINS_PREFIX)?
        .into_values()
        .collect();
    Ok(Offer {
        changes,
        landed,
        pins,
    })
}

fn build_open_changes(open_changes: &[Value], self_machine: &str) -> BTreeMap<String, ChangeEntry> {
    let mut changes = BTreeMap::new();
    for ch in open_changes {
        // 没有目录挂着的改动（落地被撤回、内核重开时目录早已收尾）不是谁在做的活，
        // 命令行下一次收尾就关掉它；推出去会在对端闪现一个“进行中的改动”。
        if !is_own_change(ch, self_machine) || ch["dir"]["attached"] == Value::Bool(false) {
            continue;
        }
        let Some(cid) = ch["id"].as_str() else {
            continue;
        };
        let Some(latest_commit) = ch["latest"]["commit"].as_str() else {
            continue;
        };
        let head = ch["latest"]["head"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let dir = ManifestDir::from_center_dir(&ch["dir"]);
        changes.insert(
            cid.to_string(),
            ChangeEntry {
                latest: Some(latest_commit.to_string()),
                head,
                dir,
            },
        );
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_change_no_directory_holds_is_not_listed_as_in_progress() {
        let held = json!({"id": "c1", "latest": {"commit": "v1"}, "dir": {"machine": "m", "attached": true}});
        let reopened = json!({"id": "c2", "latest": {"commit": "v2"}, "dir": {"machine": "m", "attached": false}});
        let changes = build_open_changes(&[held, reopened], "m");
        assert_eq!(changes.keys().collect::<Vec<_>>(), ["c1"]);
    }
}
