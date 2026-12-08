//! Catching idle work directories up with main, and reporting work-directory state.
use super::{Outcome, WorkDir, ask, strings, text};
use aigit_core::error::Result;
use aigit_core::store::{MAIN, Store, test_pause};
use serde_json::{Value, json};
use std::collections::HashSet;

/// Main has moved and no command is running here: bring it into the files,
/// as `sync` run here would, but only into files this directory has not
/// changed itself. If a file changed here would have to be written, or main
/// and this directory conflict, nothing here is changed at all: that is left
/// to whoever works here. Returns whether main was brought in.
///
/// Nothing is recorded for the directory's change and it is not closed: what
/// a directory tells the center is told by commands run in it.
pub fn catch_up(store: &Store, wd: &mut WorkDir) -> Result<bool> {
    // Half way through something: for a command run here to finish.
    if wd.midway().is_some() {
        return Ok(false);
    }
    // No telling what the files are based on (no commit yet, a history of
    // its own, HEAD on a ref of ours): nothing to bring main into.
    let Ok(base) = wd.base(store) else {
        return Ok(false);
    };
    if store.git.ref_commit(MAIN)?.as_deref() == Some(base.as_str()) {
        return Ok(false);
    }
    // Its landing is waiting in the queue. The command that asked for it
    // takes main in when that is done, or the next one run here does.
    if let Some(change) = &wd.state.change {
        let st = ask(store, json!({"op": "status", "change": change}))?;
        let waiting = ["queued", "asking", "landing"];
        if waiting.iter().any(|state| st["queue"]["state"] == *state) {
            return Ok(false);
        }
    }
    let tree = wd.snapshot()?;
    let m = ask(
        store,
        json!({"op": "merge", "change": wd.state.change, "tree": tree, "base": base}),
    )?;
    let (main, merged) = (text(&m["main"]), text(&m["tree"]));
    if main == base || !strings(&m["conflicts"]).is_empty() {
        return Ok(false);
    }
    // The files that would be written, and the files changed here.
    let written = store.git.changed_paths(&tree, &merged)?;
    let own = store.git.changed_paths(&text(&m["base_tree"]), &tree)?;
    let own: HashSet<String> = own.into_iter().collect();
    if written.iter().any(|path| own.contains(path)) {
        return Ok(false);
    }
    match wd.apply(&tree, &merged) {
        // A file was touched just now, or one git does not track is in the way.
        Err(e) if e.code == "changed" => return Ok(false),
        other => other?,
    }
    wd.merging_in(main)?;
    wd.state.caught_up_from.get_or_insert(base);
    wd.save()?;
    wd.finalize(store, &merged)?;
    Ok(true)
}

/// What the directory and its change look like now.
pub fn report(store: &Store, wd: &mut WorkDir, out: Outcome, read: bool) -> Result<Value> {
    test_pause("report");
    let main = store.reconcile()?;
    let base = wd.base(store)?;
    let change = wd
        .state
        .change
        .clone()
        .or(out.closed.as_ref().map(|c| c.0.clone()));
    let mut status = Value::Null;
    let mut events = vec![];
    // Said by every report until one that reads (`sync`, `land`) has said it.
    let caught_up_from = wd.state.caught_up_from.clone();
    let mut noted = read && caught_up_from.is_some();
    if noted {
        wd.state.caught_up_from = None;
    }
    if let Some(change) = &change {
        status = ask(store, json!({"op": "status", "change": change}))?;
        // A report that does not read (`publish`) waits on nothing: it shows
        // the events already on the disk, and the reading one the rest.
        let ev = ask(
            store,
            json!({
                "op": "events",
                "since": wd.state.cursor,
                "change": change,
                "limit": 200,
                "on_disk": !read,
                "exclude": ["main_advanced"],
            }),
        )?;
        events = ev["events"].as_array().cloned().unwrap_or_default();
        if read {
            wd.state.cursor = ev["next"].as_i64().unwrap_or(wd.state.cursor);
            noted = true;
        }
    }
    if noted {
        wd.save()?;
    }
    // Landings main was put back from with git that this directory took in
    // (HEAD, or a main it is part way through taking in): its next landing
    // brings them back.
    let head = wd.head()?;
    let mut heads = vec![head.clone()];
    heads.extend(wd.state.merging.as_ref().map(|m| m.main.clone()));
    let carried = aigit_core::dropped::carried(store, &heads, &main)?;
    Ok(json!({
        "workdir": wd.root.to_string_lossy(),
        "branch": wd.branch()?,
        "main": main,
        "machine": store.machine_id()?,
        "merge_rules": store.merge_rules_fingerprint()?,
        "base": base,
        // The commit HEAD is at: a plugin reads it here instead of asking git.
        "head": head,
        "behind": base != main,
        "merged": out.merged,
        "caught_up_from": caught_up_from,
        "published": out.published,
        "pending": out.pending,
        "unresolved": wd.state.unresolved,
        "closed": out.closed.map(|c| c.1),
        "status": status,
        "events": events,
        "carried": carried,
        // From when the center took a directory off the branch main. It no
        // longer does; kept for programs that read it. Can go when the
        // output is next given a new version.
        "parked": false,
    }))
}
