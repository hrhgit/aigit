use crate::checks::Check;
use crate::history::Park;
use crate::state::{Journal, Store};
use crate::trees::Paths;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::git::{Git, trailers};
use aigit_plugin_kit::tell::{
    TellAction, TellOutcome, TellRecipient, TellReq, TellTarget, send_tell,
};
use aigit_plugin_kit::{Result, aigit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

pub fn notify(git: &Git, store: &Store, park: &Park, journal: &mut Journal) -> Result<()> {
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
    for (dir, paths) in &upgrade.targets {
        if journal.notified.contains(dir) {
            continue;
        }
        let paths: Vec<_> = paths.iter().cloned().collect();
        let text = format!(
            "任务卡 {} 的接口升级已停放（{}）。{}。请在本目录运行 `aigit park join {}`，适配 {} 后用 `aigit publish` 记下版本。各目录都适配好并通过检查后一起放回。",
            upgrade.card,
            park.id,
            upgrade.alters.join("、"),
            park.id,
            paths.join("、")
        );
        let report = send_tell(
            &git.common_dir,
            &TellReq {
                target: TellTarget::LocalDir(dir),
                key: &key,
                action: TellAction::Say {
                    to: TellRecipient::Responsible,
                    text: &text,
                    todo: true,
                    paths: &paths,
                    version: None,
                    main: None,
                },
            },
        );
        let reason = report.outcome.held_reason();
        if let Some(reason) = reason {
            if journal
                .tell_errors
                .get(dir)
                .is_some_and(|old| old == reason)
            {
                continue;
            }
            journal.tell_errors.insert(dir.clone(), reason.to_owned());
        } else {
            journal.tell_errors.remove(dir);
            journal.notified.insert(dir.clone());
        }
        store.save(&format!("{}.json", park.id), journal)?;
    }
    Ok(())
}

pub fn clear(git: &Git, id: &str, notified: &BTreeSet<String>) -> Result<()> {
    let key = format!("aigit-park:upgrade:{id}");
    for dir in notified {
        if !std::path::Path::new(dir).try_exists()? {
            continue;
        }
        let report = send_tell(
            &git.common_dir,
            &TellReq {
                target: TellTarget::LocalDir(dir),
                key: &key,
                action: TellAction::Clear,
            },
        );
        if !matches!(report.outcome, TellOutcome::NoAgent | TellOutcome::DirGone)
            && let Some(reason) = report.outcome.held_reason()
        {
            return aigit_plugin_kit::err(reason, format!("撤回 {dir} 的适配待办失败"));
        }
    }
    Ok(())
}
