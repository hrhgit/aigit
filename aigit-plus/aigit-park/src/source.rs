//! A remote checkout travels as an ordinary draft. Only the landing's
//! machine can put it back, using the exact park recorded on its trunk.
use crate::history::Park;
use crate::trees;
use crate::work::Version;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::{Git, trailers};
use aigit_plugin_kit::{Error, Result, err};
use serde::Serialize;
use serde_json::json;

#[derive(Serialize)]
pub struct Source {
    pub machine: String,
    landing: String,
    change: String,
    version: String,
    park: String,
}

impl Source {
    pub fn read(git: &Git, park: &Park) -> Result<Self> {
        let landing = park
            .parked
            .first()
            .ok_or_else(|| Error::new("park_source", "停放记录缺少来源落地"))?;
        let message = git.ok(&["show", "-s", "--format=%B", landing])?;
        let field = |key: &str| match trailers(&message, key).as_slice() {
            [value] if !value.is_empty() => Ok(value.clone()),
            _ => err(
                "park_source",
                format!("来源提交 {landing} 缺少唯一的 {key}"),
            ),
        };
        let machine = field("Aigit-Machine")?
            .split_whitespace()
            .next()
            .ok_or_else(|| Error::new("park_source", "来源机器号为空"))?
            .to_owned();
        let stop = git.ok(&["show", "-s", "--format=%B", &park.commit])?;
        if !landing.starts_with(&park.id)
            || git.commit_parents(&park.commit)? != [park.parent.as_str()]
            || trailers(&stop, "Aigit-Park") != [park.id.as_str()]
            || trailers(&stop, "Aigit-Parked") != park.parked
            || !trailers(&stop, "Aigit-Before-Advance")
                .contains(&format!("park {machine} {}", park.id))
            || !git.is_ancestor(landing, &park.parent)?
        {
            return err("park_source", "停放编号或来源提交与主干不符");
        }
        let change = field("Aigit-Change")?;
        let version = field("Aigit-Version")?;
        if git.has_commit(&version)? {
            let draft = git.ok(&["show", "-s", "--format=%B", &version])?;
            if trailers(&draft, "Aigit-Change") != [change.as_str()]
                || trailers(&draft, "Aigit-Machine")
                    .first()
                    .and_then(|s| s.split_whitespace().next())
                    != Some(machine.as_str())
            {
                return err("park_source", "来源版本与落地改动号不符");
            }
        }
        Ok(Self {
            machine,
            landing: landing.clone(),
            change,
            version,
            park: park.commit.clone(),
        })
    }

    fn key(&self) -> String {
        format!("park-join-{}", &self.landing[..12])
    }

    fn stamp(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            self.machine, self.change, self.version, self.landing, self.park
        )
    }

    pub fn label(&self) -> String {
        format!("{}={}", self.key(), self.stamp())
    }

    pub fn repairs(
        &self,
        git: &Git,
        client: &Client,
        park: &Park,
    ) -> Result<Vec<(String, Version)>> {
        let changes = client.request(&json!({"op":"changes","open":true,"with":["dir"]}))?;
        let key = self.key();
        let stamp = self.stamp();
        let mut repairs = Vec::new();
        for item in changes["changes"].as_array().into_iter().flatten() {
            let latest = &item["latest"];
            if item["latest_landed"] == true || latest["labels"][&key] != stamp {
                continue;
            }
            let Some(machine) = item["dir"]["machine"].as_str() else {
                continue;
            };
            if machine == self.machine || latest["who"]["machine_id"] != machine {
                continue;
            }
            let version: Version = serde_json::from_value(latest.clone())?;
            if !git.is_ancestor(&park.commit, &version.base)? {
                continue;
            }
            let base = match trees::joined_base(git, park, &version.base)? {
                Ok(base) => base,
                Err(problem) => return err(problem.reason, problem.text),
            };
            if git.tree_of(&base)? == git.tree_of(&version.commit)? {
                continue;
            }
            let id = item["id"]
                .as_str()
                .ok_or_else(|| Error::new("park_source", "缺少接手改动号"))?;
            repairs.push((format!("{machine}:{id}"), Version { base, ..version }));
        }
        repairs.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(repairs)
    }
}
