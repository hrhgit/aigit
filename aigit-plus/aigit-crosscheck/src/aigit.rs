//! 运行 aigit：列出还开着的改动、它们的最新版本和工作目录。

use crate::Result;
use crate::git::Repo;
use aigit_plugin_kit::aigit;

/// 一个还开着、发过版本的改动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenChange {
    pub id: String,
    pub title: String,
    /// 最新一版的提交。
    pub commit: String,
    /// 它的基线。
    pub base: String,
    /// 改动第一版的基线：工作目录后来跟上了主干，基线会往前走，这个不变。
    pub origin: String,
    /// 最新一版是什么时候记下的。
    pub created: i64,
    /// 最近一次从哪个工作目录交上来：本机目录，或 `dir_gone`（目录已删但改动仍开着，如排队中受
    /// `expect.queued: false` 保留或撤回重开且原目录已删）/`dir_remote`/`dir_unknown`。
    pub dir: std::result::Result<String, &'static str>,
    /// 来源目录路径（本机、远端或已删只要中心记着都有），用于向别的目录展示名字。
    pub dir_path: Option<String>,
}

/// 所有还开着、发过版本的改动：一次 `changes` 问完，不逐个 `show`。
pub fn open_changes(repo: &Repo) -> Result<Vec<OpenChange>> {
    Ok(snapshot(repo)?.1)
}

/// 主干和在途改动取自同一次中心读取，避免把落地前的版本配到落地后的主干上。
pub(crate) fn snapshot(repo: &Repo) -> Result<(Option<String>, Vec<OpenChange>)> {
    let resp = match aigit_plugin_kit::center::changes_open(&repo.common_dir, false) {
        Ok(resp) => resp,
        // 尚未建中心的普通 Git 仓库允许手动查到空结果。
        Err(e) if e.is_code("not_initialized") && repo.main_commit()?.is_none() => {
            return Ok((None, Vec::new()));
        }
        Err(e) => {
            return crate::err(
                "aigit",
                format!("aigit request changes 失败：{}", e.message),
            );
        }
    };
    let (Some(main), Some(items)) = (resp.get("main"), resp["changes"].as_array()) else {
        return crate::err("aigit", "aigit request changes 缺少主干或改动列表");
    };
    let mut res = Vec::new();
    for item in items {
        // 最新一版已经落地且未撤回的改动，内容已在主干上（只是工作目录还没来得及关），
        // 不再当成未落地的在途改动去和主干比。
        if item["ok"] != true || item["latest_landed"] == true {
            continue;
        }
        let v = &item["latest"];
        let Some(id) = item["id"].as_str() else {
            continue;
        };
        let (Some(commit), Some(base)) = (v["commit"].as_str(), v["base"].as_str()) else {
            continue;
        };
        res.push(OpenChange {
            id: id.to_string(),
            title: item["title"].as_str().unwrap_or("").to_string(),
            commit: commit.to_string(),
            base: base.to_string(),
            origin: item["first_base"].as_str().unwrap_or(base).to_string(),
            created: v["created"].as_i64().unwrap_or(0),
            dir: aigit::parse_change_dir(&item["dir"]),
            dir_path: item["dir"]["path"].as_str().map(str::to_string),
        });
    }
    Ok((main.as_str().map(str::to_owned), res))
}
