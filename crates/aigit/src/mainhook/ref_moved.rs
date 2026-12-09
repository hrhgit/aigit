//! Telling whoever puts the branch `main` back with git that landings are
//! dropped (`docs/core/main-branch.md`, "退回主干"). git's
//! `reference-transaction` hook sees every ref git moves; once a move of
//! `aigit.main` is done, `aigit main-hook --moved` looks whether it went
//! back from main and left landings behind, and only then says so, in the
//! terminal of the one who did it. The next aigit command takes main there
//! as before (`mirror/align.rs`); it says the same when nobody has (`dropped_text`).
use super::{enabled, find_aigit, find_orig};
use crate::mirror::branch;
use aigit_core::dropped;
use aigit_core::error::Result;
use aigit_core::git;
use aigit_core::store::{MAIN, Store};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

pub(super) const HOOK_NAME: &str = "reference-transaction";
pub(super) const ORIG_NAME: &str = "reference-transaction.aigit-orig";
pub(super) const MARKER: &str = "# aigit-moved-hook";

/// Meta key storing the `seq` of the last `landings_dropped` event already
/// announced to the user (so resetting back to the same commit later warns again).
const TOLD: &str = "told_dropped";
/// Meta key recording `"<from> <main>"` announced live by the hook before the
/// next command moves `refs/aigit/main` and emits `landings_dropped`.
const TOLD_HOOK: &str = "told_dropped_hook";

/// The hook. The one that was there before keeps getting every call, with
/// what git said on standard input, and its answer is git's answer. Ours
/// only looks once a transaction is done, and not at those of a git aigit
/// itself started.
pub(super) fn build_script(exe: Option<&str>, orig: Option<&str>) -> String {
    let mut lines = vec![MARKER.to_string(), "rc=0".to_string()];
    match orig {
        Some(orig_name) => {
            lines.push("input=$(cat)".to_string());
            lines.extend(find_orig(orig_name));
            lines.extend([
                "if [ -x \"$orig\" ]; then".to_string(),
                "  printf '%s\\n' \"$input\" | \"$orig\" \"$@\"".to_string(),
                "  rc=$?".to_string(),
                "fi".to_string(),
                "[ \"$1\" = committed ] || exit \"$rc\"".to_string(),
                format!("[ -n \"${{{}:-}}\" ] && exit \"$rc\"", git::NESTED),
            ]);
        }
        // Nothing else to hand it to: most calls end before reading, and
        // `aigit.mainHookChained` tells core it can skip this hook for `refs/aigit/*`.
        None => lines.extend([
            "[ \"$1\" = committed ] || exit 0".to_string(),
            format!("[ -n \"${{{}:-}}\" ] && exit 0", git::NESTED),
            "input=$(cat)".to_string(),
        ]),
    }
    lines.extend(["case \"$input\" in *\" refs/heads/\"*) ;; *) exit \"$rc\" ;; esac".to_string()]);
    lines.extend(find_aigit(exe));
    lines.extend([
        "if [ -n \"$aigit\" ]; then".to_string(),
        "  printf '%s\\n' \"$input\" | \"$aigit\" main-hook --moved || true".to_string(),
        "fi".to_string(),
        "exit \"$rc\"".to_string(),
    ]);
    lines.join("\n") + "\n"
}

/// `aigit main-hook --moved`: never fails what git has done already.
pub(super) fn run(dir: &Path) -> Value {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    match look(dir, &input) {
        Ok(found) => found,
        Err(e) if matches!(e.code, "not_a_repo" | "not_initialized") => {
            json!({"action": "skip", "reason": e.code})
        }
        Err(e) => {
            eprintln!(
                "aigit: 主检出钩子（reference-transaction）没能看分支移动之后有没有落地被丢下：{}",
                e.message
            );
            json!({"action": "error", "error": e.message})
        }
    }
}

fn zero(id: &str) -> bool {
    id.bytes().all(|b| b == b'0')
}

fn look(dir: &Path, input: &str) -> Result<Value> {
    let store = Store::discover(dir)?;
    if !enabled(&store.git) {
        return Ok(json!({"action": "skip", "reason": "disabled"}));
    }
    let main_ref = branch::branch_ref(&store);
    let moved = input.lines().find_map(|line| {
        let mut words = line.split(' ');
        let (old, new, name) = (words.next()?, words.next()?, words.next()?);
        (name == main_ref && !zero(old) && !zero(new)).then(|| (old.to_string(), new.to_string()))
    });
    let Some((old, new)) = moved else {
        return Ok(json!({"action": "skip", "reason": "other_ref"}));
    };
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(json!({"action": "skip", "reason": "no_main"}));
    };
    if new == main {
        let _ = store.delete_metas(&[TOLD_HOOK]);
    }
    // Main follows the branch back only when the branch had all of main
    // (`mirror/align.rs`); and only a move that leaves something behind drops anything.
    if !store.git.is_ancestor(&main, &old)? || store.git.is_ancestor(&old, &new)? {
        return Ok(json!({"action": "skip", "reason": "not_back"}));
    }
    let (lost, files) = dropped::lost_between(&store, &new, &main)?;
    if lost.is_empty() {
        return Ok(json!({"action": "skip", "reason": "nothing_dropped"}));
    }
    let carriers = dropped::carrier_count(&store, &lost, &new)?;
    eprintln!("{}", words(lost.len(), &files, carriers, &old, &new));
    store.set_meta(TOLD_HOOK, &format!("{main} {new}"))?;
    Ok(json!({"action": "told", "landings": lost, "carriers": carriers}))
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

/// What the one who put main back is told. `carriers`: how many open changes
/// have taken the dropped landings in (kernel definition).
fn words(n: usize, files: &[String], carriers: usize, old: &str, new: &str) -> String {
    let mut shown: Vec<&str> = files.iter().take(12).map(String::as_str).collect();
    if files.len() > 12 {
        shown.push("……");
    }
    let (old, new, shown) = (short(old), short(new), shown.join("、"));
    let others = match carriers {
        0 => "别的目录并过这些内容的话，下次落地会把它们带回主干。".to_string(),
        n => format!("有 {n} 个别的目录已经并过这些内容，它们下次落地会把这些内容带回主干。"),
    };
    format!(
        "aigit：主干退回到 {new}，丢下了 {n} 次落地（{shown}）。{others}要让大家一起退：先 git reset --keep {old} 放回去，再运行 aigit revert --to {new}。"
    )
}

/// Said on standard error by a command that found main put back with
/// landings dropped, when this `landings_dropped` event has not been told yet.
pub fn dropped_text(store: &Store, said: &Value) -> Option<String> {
    let seq = said["seq"].as_i64()?;
    let seq_str = seq.to_string();
    let main = said["main"].as_str()?;
    let old = said["from"].as_str().unwrap_or("");
    if store.meta(TOLD).ok().flatten().as_deref() == Some(seq_str.as_str()) {
        return None;
    }
    let hook_key = format!("{old} {main}");
    let hook_told = store.meta(TOLD_HOOK).ok().flatten().as_deref() == Some(hook_key.as_str());
    let _ = store.set_meta(TOLD, &seq_str);
    let _ = store.delete_metas(&[TOLD_HOOK]);
    if hook_told {
        return None;
    }
    let landings = said["landings"].as_array()?;
    let paths = landings
        .iter()
        .flat_map(|l| crate::workdir::strings(&l["paths"]));
    let files: Vec<String> = paths.collect::<BTreeSet<_>>().into_iter().collect();
    let carriers = said["carriers"].as_array().map_or(0, Vec::len);
    Some(words(landings.len(), &files, carriers, old, main))
}
