use crate::checks::Check;
use crate::history::Park;
use crate::state::Journal;
use crate::trees::Paths;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::{Git, trailers};
use aigit_plugin_kit::{Result, aigit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Deserialize, Serialize)]
pub struct Upgrade {
    pub card: String,
    #[serde(default)]
    pub machine: String,
    pub alters: Vec<String>,
    pub targets: BTreeMap<String, Paths>,
    pub unassigned: Paths,
}

#[derive(Deserialize)]
struct Card {
    id: String,
    alters: Vec<String>,
    landed: Vec<String>,
}

pub fn declared(
    git: &Git,
    client: &Client,
    machine: &str,
    origin: &str,
    main: &str,
    checks: &[Check],
) -> Result<Option<Upgrade>> {
    if checks.iter().all(|check| check.test.is_some()) {
        return Ok(None);
    }
    let mut answer = match client.json(&["card", "ls", "--all"]) {
        Ok(answer) => answer,
        Err(error) if error.code == "plugin_not_found" => return Ok(None),
        Err(error) => return Err(error),
    };
    let cards: Vec<Card> = serde_json::from_value(answer["cards"].take())?;
    let Some(card) = cards
        .into_iter()
        .find(|card| !card.alters.is_empty() && card.landed.iter().any(|commit| commit == origin))
    else {
        return Ok(None);
    };
    let mut upgrade = Upgrade {
        card: card.id,
        machine: machine.to_owned(),
        alters: card.alters,
        targets: BTreeMap::new(),
        unassigned: Paths::new(),
    };
    let paths: Paths = checks
        .iter()
        .filter(|check| check.test.is_none())
        .filter_map(|check| check.path.clone())
        .collect();
    for path in paths {
        let message = git.ok(&[
            "--literal-pathspecs",
            "log",
            "--first-parent",
            "-1",
            "--grep=^Aigit-Change:",
            "--format=%B",
            main,
            "--",
            &path,
        ])?;
        let dir = trailers(&message, "Aigit-Change")
            .pop()
            .and_then(|change| aigit::change_dir(&git.common_dir, &change).ok());
        if let Some(dir) = dir {
            upgrade.targets.entry(dir).or_default().insert(path);
        } else {
            upgrade.unassigned.insert(path);
        }
    }
    Ok(Some(upgrade))
}

pub fn notify(git: &Git, park: &Park, journal: &Journal) -> Result<()> {
    let Some(upgrade) = &park.upgrade else {
        return Ok(());
    };
    // A runner cannot ask a directory to join a repair owned by another center.
    if journal.remote_origin
        || (!upgrade.machine.is_empty()
            && upgrade.machine
                != Client::new(&git.common_dir).request(&serde_json::json!({"op":"main"}))?["machine"])
    {
        return Ok(());
    }
    let key = format!("aigit-park:upgrade:{}", park.id);
    let mut items = Vec::new();
    for (dir, paths) in &upgrade.targets {
        let paths: Vec<_> = paths.iter().cloned().collect();
        let text = format!(
            "任务卡 {} 的接口升级已停放（{}）。{}。请在本目录运行 `aigit park join {}`，适配 {} 后用 `aigit publish` 记下版本。各目录都适配好并通过检查后一起放回。",
            upgrade.card,
            park.id,
            upgrade.alters.join("、"),
            park.id,
            paths.join("、")
        );

        items.push(serde_json::json!({"key":key,"about":{"dir":dir},"need":"act","text":text,"paths":paths}));
    }
    sync(git, &park.id, items)
}

pub fn sync(git: &Git, id: &str, items: Vec<serde_json::Value>) -> Result<()> {
    if git.config_local("aigit-dispatch.guard.fix")?.as_deref() != Some("v1") {
        return Ok(());
    }
    let Some(main) = git.main_commit()? else {
        return Ok(());
    };
    let store = crate::state::Store::new(git);
    let seq = store.read::<u64>("fix-seq")?.unwrap_or_default() + 1;
    store.save("fix-seq", &seq)?;
    let data =
        serde_json::to_vec(&serde_json::json!({"version":1,"seq":seq,"items":items,"main":main}))?;
    let out = aigit::run(
        &git.common_dir,
        &["fix", "sync", "--source", &format!("park-{id}"), "--json"],
        Some(&data),
    )
    .ok_or_else(|| aigit_plugin_kit::Error::new("aigit", "无法运行 aigit fix sync"))?;
    let response: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    if response["error"] != "plugin_not_found" {
        aigit_plugin_kit::center::checked(response, "aigit fix sync", &out.stderr)?;
    }
    Ok(())
}
