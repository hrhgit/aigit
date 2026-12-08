//! Telling whoever puts the branch `main` back with git that landings are
//! dropped (docs/core/main-branch.md, "退回主干"). git's
//! `reference-transaction` hook sees every ref git moves; once a move of
//! `aigit.main` is done, `aigit main-hook --moved` looks whether it went
//! back from main and left landings behind, and only then says so, in the
//! terminal of the one who did it. The next aigit command takes main there
//! as before (`mirror.rs`); it says the same when nobody has (`dropped_text`).
use crate::mainhook::{enabled, find_aigit, find_orig};
use crate::mirror;
use aigit_core::error::Result;
use aigit_core::git::{self, trailers};
use aigit_core::store::{MAIN, Store, meta_set, one};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;

pub const HOOK_NAME: &str = "reference-transaction";
pub const ORIG_NAME: &str = "reference-transaction.aigit-orig";
pub const MARKER: &str = "# aigit-moved-hook";

/// Where the meta table notes the main a person was told about by the hook.
const TOLD: &str = "told_dropped";

/// The hook. The one that was there before keeps getting every call, with
/// what git said on standard input, and its answer is git's answer. Ours
/// only looks once a transaction is done, and not at those of a git aigit
/// itself started.
pub fn build_script(exe: Option<&str>, orig: Option<&str>) -> String {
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
        // refs other than branches are made without asking it.
        None => lines.extend([
            git::BRANCHES_ONLY.to_string(),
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
pub fn run(dir: &Path) -> Value {
    let mut input = String::new();
    let _ = std::io::stdin().read_to_string(&mut input);
    match look(dir, &input) {
        Ok(found) => found,
        Err(e) if matches!(e.code, "not_a_repo" | "not_initialized") => {
            json!({"action": "skip", "reason": e.code})
        }
        Err(e) => {
            eprintln!("aigit: 没能看分支移动之后有没有落地被丢下：{}", e.message);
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
    let branch = format!("refs/heads/{}", store.main_branch);
    let moved = input.lines().find_map(|line| {
        let mut words = line.split(' ');
        let (old, new, name) = (words.next()?, words.next()?, words.next()?);
        (name == branch && !zero(old) && !zero(new)).then(|| (old.to_string(), new.to_string()))
    });
    let Some((old, new)) = moved else {
        return Ok(json!({"action": "skip", "reason": "other_ref"}));
    };
    let Some(main) = store.git.ref_commit(MAIN)? else {
        return Ok(json!({"action": "skip", "reason": "no_main"}));
    };
    // Main follows the branch back only when the branch had all of main
    // (`mirror.rs`); and only a move that leaves something behind drops anything.
    if !store.git.is_ancestor(&main, &old)? || store.git.is_ancestor(&old, &new)? {
        return Ok(json!({"action": "skip", "reason": "not_back"}));
    }
    let mut lost = vec![];
    let mut files = BTreeSet::new();
    for c in store.git.log_first_parent(Some(&new), &main)? {
        if trailers(&c.message, "Aigit-Version").is_empty() {
            continue;
        }
        let sql = "SELECT 1 FROM landings WHERE main_commit=?1
                   AND main_commit NOT IN (SELECT landing FROM reverted)";
        if one::<i64>(&store.db, sql, [&c.id])?.is_some() {
            let info = store.git.commit_info(&c.id)?;
            if let Some(parent) = info.parents.first() {
                let before = store.git.tree_of(parent)?;
                files.extend(store.git.changed_paths(&before, &info.tree)?);
            }
            lost.push(c.id);
        }
    }
    if lost.is_empty() {
        return Ok(json!({"action": "skip", "reason": "nothing_dropped"}));
    }
    let carriers = carrier_dirs(&store, &lost)?;
    let files: Vec<String> = files.into_iter().collect();
    eprintln!("{}", words(lost.len(), &files, carriers, &old, &new));
    store.write(|db| meta_set(db, TOLD, &new))?;
    Ok(json!({"action": "told", "landings": lost, "carriers": carriers}))
}

/// Count worktrees carrying any landing in `lost` (in `HEAD` or an in-progress
/// `merging.main`), used by both the `reference-transaction` hook and the
/// fallback message (`dropped_text`) so both report the same carrier count.
fn carrier_dirs(store: &Store, lost: &[String]) -> Result<usize> {
    if lost.is_empty() {
        return Ok(0);
    }
    let mut carriers = 0;
    for (path, _) in mirror::worktrees(store)? {
        let dir = Path::new(&path);
        let mut heads = vec![];
        if let Some(head) = store.git.at(dir).rev("HEAD").ok().flatten() {
            heads.push(head);
        }
        if let Some(merging) = crate::workdir::WorkDir::glance(store, dir).and_then(|s| s.merging) {
            heads.push(merging.main);
        }
        let has = |l: &String| {
            heads
                .iter()
                .any(|h| store.git.is_ancestor(l, h).unwrap_or(false))
        };
        if lost.iter().any(has) {
            carriers += 1;
        }
    }
    Ok(carriers)
}

fn short(id: &str) -> &str {
    &id[..12.min(id.len())]
}

/// What the one who put main back is told. `carriers`: how many other
/// directories are known to have taken the landings in, if that is known.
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
/// landings dropped, when the hook has not told anyone of that main.
pub fn dropped_text(store: &Store, said: &Value) -> Option<String> {
    let main = said["main"].as_str()?;
    if store.meta(TOLD).ok().flatten().as_deref() == Some(main) {
        return None;
    }
    let landings = said["landings"].as_array()?;
    let lost_ids: Vec<String> = landings
        .iter()
        .filter_map(|l| l["landing"].as_str().map(str::to_string))
        .collect();
    let paths = landings
        .iter()
        .flat_map(|l| crate::workdir::strings(&l["paths"]));
    let files: Vec<String> = paths.collect::<BTreeSet<_>>().into_iter().collect();
    let open_carriers = said["carriers"].as_array().map_or(0, Vec::len);
    let carriers = carrier_dirs(store, &lost_ids)
        .unwrap_or(open_carriers)
        .max(open_carriers);
    let old = said["from"].as_str().unwrap_or("");
    Some(words(landings.len(), &files, carriers, old, main))
}
