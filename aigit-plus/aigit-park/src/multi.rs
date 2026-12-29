//! The multi hook runs before the local trunk changes. Keep compilation and
//! repair handoff in the ordinary worker, after the new history is visible.
use crate::checks::Probes;
use crate::history::{History, Landing, Park};
use crate::state::{Journal, Store};
use crate::work;
use aigit_plugin_kit::center::Client;
use aigit_plugin_kit::fsutil::try_lock_exclusive;
use aigit_plugin_kit::git::Git;
use aigit_plugin_kit::{Result, err};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub const FACT: &str = "aigit-multi.fact.park";
pub const BEFORE: &str = "aigit-multi.beforeAdvance.park";
pub const BEFORE_VERSION: &str = "v1:required";
const REF: &str = "refs/aigit/facts/park";
const PEERS: &str = "peers.json";

pub fn register(git: &Git, store: &Store, enabled: bool) -> Result<bool> {
    if !enabled {
        let mut changed = git.unset_local_config(FACT)?;
        changed |= git.unset_local_config(BEFORE)?;
        git.delete_ref(REF)?;
        store.forget(PEERS)?;
        return Ok(changed);
    }
    let mut changed = false;
    for (key, value) in [(BEFORE, BEFORE_VERSION), (FACT, "v1:both")] {
        if git.config_local(key)?.as_deref() != Some(value) {
            git.set_local_config(key, value)?;
            changed = true;
        }
    }
    let blob = git
        .run_input(&["hash-object", "-w", "--stdin"], Some(br#"{"version":1}"#))?
        .checked(|| "git hash-object".into())?
        .text();
    if git.read_ref(REF)?.as_deref() != Some(&blob) {
        git.update_ref(REF, &blob)?;
        changed = true;
    }
    Ok(changed)
}

#[derive(Deserialize)]
pub struct Receive {
    protocol: u32,
    op: String,
    sources: BTreeMap<String, String>,
}

pub fn receive(git: &Git, store: &Store, input: Receive) -> Result<Value> {
    if input.protocol != 1 || input.op != "receive" {
        return err("protocol", "停放事实需要 multi-facts v1 receive");
    }
    let mut peers = BTreeSet::new();
    for (machine, blob) in input.sources {
        let data = git.checked(&["cat-file", "blob", &blob])?;
        if serde_json::from_slice::<Value>(&data.stdout)? == json!({"version":1}) {
            peers.insert(machine);
        }
    }
    if store.read::<BTreeSet<String>>(PEERS)?.as_ref() != Some(&peers) {
        store.save(PEERS, &peers)?;
    }
    Ok(json!({"ok":true,"protocol":1,"op":"receive"}))
}

pub fn unsupported<'a>(git: &Git, landings: &'a [Landing]) -> Result<Option<&'a Landing>> {
    if landings.iter().all(|landing| landing.remote.is_none()) {
        return Ok(None);
    }
    let peers = Store::new(git)
        .read::<BTreeSet<String>>(PEERS)?
        .unwrap_or_default();
    Ok(landings.iter().find(|landing| {
        landing
            .remote
            .as_ref()
            .is_some_and(|machine| !peers.contains(machine))
    }))
}

#[derive(Deserialize)]
pub struct Before {
    version: u32,
    from: String,
    to: String,
}

pub fn prepare(git: &Git, client: &Client, store: &Store, input: Before) -> Result<Value> {
    if input.version != 1 {
        return err("protocol", "推进前停放需要 version 1");
    }
    let history = History::introduced(git, &input.from, &input.to)?;
    if history.parks.is_empty() {
        return Ok(json!({"ok":true}));
    }
    let Some(_lock) = try_lock_exclusive(&store.root.join("worker.lock"))? else {
        return err("busy", "停放后台正在工作，下一轮同步再占位");
    };
    let versions = work::versions(client)?;
    for (id, park) in &history.parks {
        let name = format!("{id}.json");
        let mut journal = match store.read::<Journal>(&name)? {
            Some(existing) => existing,
            None => {
                let mut journal = work::local_authors(git, client, park)?;
                // An offline repair may already be recorded. Check its base and
                // affected files against the failing landing during restoration.
                journal.incoming = true;
                journal
            }
        };
        if journal.incoming {
            journal
                .dirs
                .extend(versions.iter().map(|(dir, _)| dir.clone()));
            work::occupy(store, id, &mut journal)?;
        }
    }
    Ok(json!({"ok":true}))
}

pub fn settle(
    probes: &Probes<'_>,
    client: &Client,
    store: &Store,
    park: &Park,
    main: &str,
    journal: &mut Journal,
) -> Result<()> {
    let mut affected = work::local_authors(probes.git, client, park)?;
    affected.dirs.extend(journal.joined.iter().cloned());
    let versions = work::versions(client)?;
    work::touched(probes.git, &versions, &mut affected)?;
    work::dependents(probes, main, park, &versions, &mut affected)?;
    let released = Journal {
        dirs: journal.dirs.difference(&affected.dirs).cloned().collect(),
        ..Journal::default()
    };
    work::release_dirs(&park.id, &released, true, None)?;
    journal.dirs = affected.dirs;
    journal.incoming = false;
    work::occupy(store, &park.id, journal)
}
