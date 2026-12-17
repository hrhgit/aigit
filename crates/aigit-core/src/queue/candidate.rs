//! Building a candidate commit on `main` for one active queue entry
//! (`land`, `revert`, or `rollback`).
use super::Kind;
use super::order::newer_than;
use super::rollback::{self, Back};
use crate::error::{Result, err};
use crate::git::Merge;
use crate::merges::{self, MergeBatch};
use crate::message;
use crate::names::{self, Who};
use crate::publish::VersionSnap;
use crate::store::Connection;
use crate::store::{Store, now, one, parsed, row};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;

/// The inputs from one queue row, including when evaluating a previous result.
#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub id: i64,
    pub kind: Kind,
    pub change: String,
    pub version: String,
    pub reverts: Option<String>,
    pub target: Option<String>,
    pub upto: Option<String>,
    pub who: Option<Who>,
    pub message: String,
    pub files: i64,
    pub candidate: Option<String>,
    pub verified: Option<crate::git::CommitInfo>,
    pub main_at: Option<String>,
}

impl Entry {
    pub(super) fn verified_tree(&self) -> Option<&str> {
        self.verified.as_ref().map(|i| i.tree.as_str())
    }

    pub(super) fn said_of(&self) -> Option<&str> {
        match self.kind {
            Kind::Rollback => None,
            Kind::Land | Kind::Revert => Some(self.change.as_str()).filter(|c| !c.is_empty()),
        }
    }

    /// Version commit consulted for version-level verdicts (`None` for revert/rollback).
    pub(super) fn version_for_verdict(&self) -> Option<&str> {
        (self.kind == Kind::Land && !self.version.is_empty()).then_some(self.version.as_str())
    }
}

/// Content and commit metadata for a freshly merged candidate.
pub(crate) struct Made {
    pub merged: Merge,
    pub message: String,
    pub who: Who,
    pub always: bool,
}

/// Outcome of Step 1 (`ensureCand`) when building a new candidate on `main`.
pub(super) enum BuildOutcome {
    Ready(Made),
    Ended {
        outcome: &'static str,
        reason: &'static str,
        detail: Value,
    },
}

struct Version {
    latest: VersionSnap,
    head: Option<String>,
    who: Who,
    title: String,
    labels: Value,
}

impl Version {
    fn read(db: &Connection, change: &str, version: &str) -> Result<Option<Version>> {
        #[cfg(feature = "native-store")]
        {
            let Some(v) = crate::store::native::Version::get(db, version)? else {
                return Ok(None);
            };
            if v.change != change {
                return Ok(None);
            }
            return Ok(Some(Version {
                latest: v.snapshot(),
                head: v.head,
                who: v.who,
                title: v.title,
                labels: parsed(v.labels),
            }));
        }
        #[cfg(not(feature = "native-store"))]
        {
            let sql =
            "SELECT seq, tree, base, name, email, machine, machine_id, agent, title, labels, head
             FROM versions WHERE commit_sha=?1";
            type VersionRow = (
                i64,
                String,
                String,
                String,
                String,
                Option<String>,
                Option<String>,
                Option<String>,
                String,
                String,
                Option<String>,
            );
            let found = row::<VersionRow>(db, sql, [version])?;
            Ok(found.map(
                |(
                    seq,
                    tree,
                    base,
                    name,
                    email,
                    machine,
                    machine_id,
                    agent,
                    title,
                    labels,
                    head,
                )| {
                    Version {
                        latest: VersionSnap {
                            change: change.to_string(),
                            version: version.to_string(),
                            seq,
                            tree,
                            base,
                        },
                        head,
                        who: Who {
                            name,
                            email,
                            machine,
                            machine_id,
                            agent,
                        },
                        title,
                        labels: parsed(labels),
                    }
                },
            ))
        }
    }
}

/// Who asked for a request that is about no one version: as the request said,
/// or this center's own name.
pub(super) fn initiator(store: &Store, said: Option<Who>) -> Who {
    said.unwrap_or_else(|| {
        names::store_local_who(store).unwrap_or_else(|_| Who::from_ident(store.git.ident()))
    })
}

/// Best-effort pre-lock speculative merge for `op: "enqueue"` (`kind = land`).
/// Runs the 3-way `git merge-tree` outside `queue.lock` into an in-memory
/// `MergeBatch` (zero SQLite writes before the lock); if `main` or merge rules
/// change before `pass_locked`, `MergeBatch` safely misses and falls back.
pub(crate) fn prepare_land_merge(store: &Store, req: &Value) -> MergeBatch {
    let mut batch = MergeBatch::default();
    let Some(change_prefix) = req.get("change").and_then(Value::as_str) else {
        return batch;
    };
    let Some(version) = req.get("version").and_then(Value::as_str) else {
        return batch;
    };
    let Ok(Some(main)) = store.git.ref_commit(crate::store::MAIN) else {
        return batch;
    };
    let Ok(change) = crate::publish::resolve(&store.db, change_prefix) else {
        return batch;
    };
    let Ok(Some(v)) = Version::read(&store.db, &change, version) else {
        return batch;
    };
    if v.latest.base == main {
        return batch;
    }
    let Ok(main_tree) = store.git.tree_of(&main) else {
        return batch;
    };
    let _ = merges::merge_onto(store, &v.latest, &main_tree, None, &mut batch);
    batch
}

/// Work out what the candidate would contain without creating a commit, or decide that
/// the entry ends immediately (`conflict`, `noop`, `missing`, `replaced`).
pub(super) fn evaluate(
    store: &Store,
    entry: &Entry,
    main: &str,
    main_tree: &str,
    batch: &mut MergeBatch,
) -> Result<BuildOutcome> {
    let made = match entry.kind {
        Kind::Land => match make_land(store, entry, main, main_tree, batch)? {
            Ok(m) => m,
            Err(end) => return Ok(end),
        },
        Kind::Revert => match make_revert(store, entry, main, main_tree, batch)? {
            Ok(m) => m,
            Err(end) => return Ok(end),
        },
        Kind::Rollback => {
            let (Some(target), Some(upto)) = (entry.target.as_deref(), entry.upto.as_deref())
            else {
                return err("db", format!("排队记录 {} 缺少退回信息", entry.id));
            };
            let back = Back {
                target: target.to_string(),
                upto: upto.to_string(),
                who: entry.who.clone(),
            };
            match rollback::make(
                store,
                &entry.message,
                &back,
                main,
                main_tree,
                entry.verified_tree(),
                batch,
            )? {
                Ok(m) => m,
                Err((outcome, reason, detail)) => {
                    return Ok(BuildOutcome::Ended {
                        outcome,
                        reason,
                        detail,
                    });
                }
            }
        }
    };
    if !made.merged.clean() {
        let message = match entry.kind {
            Kind::Land => "和主干冲突。运行 aigit merge 解决后再落地",
            Kind::Revert | Kind::Rollback => "后来的落地改过同一处，反过来并不上。主干没动",
        };
        let mut detail = json!({"paths": made.merged.conflicts, "main": main, "message": message});
        if let Some(to) = entry.target.as_deref() {
            detail["to"] = json!(to);
        }
        return Ok(BuildOutcome::Ended {
            outcome: "rejected",
            reason: "conflict",
            detail,
        });
    }
    if made.merged.tree == main_tree && !made.always {
        let mut detail = json!({"main": main});
        if let Some(to) = entry.target.as_deref() {
            detail["to"] = json!(to);
        }
        return Ok(BuildOutcome::Ended {
            outcome: "noop",
            reason: "empty",
            detail,
        });
    }
    Ok(BuildOutcome::Ready(made))
}

/// A verdict names a commit, not an attempt. In the same second Git can
/// recreate the exact commit after a cancel, or after A -> B -> A. The
/// candidate column is cleared in both cases. The event handed out with
/// that commit remains, indexed by change (NULL for rollback).
pub(super) fn commit_unique_candidate(
    store: &Store,
    entry: &Entry,
    main: &str,
    made: &Made,
) -> Result<String> {
    let ident = made.who.ident();
    let mut ts = now();
    loop {
        let candidate =
            store
                .git
                .commit_tree(&made.merged.tree, &[main], &made.message, &ident, ts)?;
        #[cfg(feature = "native-store")]
        let issued = crate::queue::native::issued(&store.db, &candidate, entry.said_of())?;
        #[cfg(not(feature = "native-store"))]
        let issued = one::<i64>(
            &store.db,
            "SELECT 1 FROM queue WHERE candidate=?1
             UNION ALL SELECT 1 FROM events WHERE change_id IS ?2 AND kind='candidate'
             AND json_extract(data,'$.candidate')=?1 LIMIT 1",
            params![candidate, entry.said_of()],
        )?
        .is_some();
        if !issued {
            return Ok(candidate);
        }
        ts += 1;
    }
}

fn make_land(
    store: &Store,
    entry: &Entry,
    main: &str,
    main_tree: &str,
    batch: &mut MergeBatch,
) -> Result<std::result::Result<Made, BuildOutcome>> {
    let Some(v) = Version::read(&store.db, &entry.change, &entry.version)? else {
        let detail = json!({"message": "中心里已经没有这个版本了", "infra": true});
        return Ok(Err(BuildOutcome::Ended {
            outcome: "rejected",
            reason: "missing",
            detail,
        }));
    };
    if let Some(newer) = newer_than(&store.db, &entry.change, Some(entry.id), v.latest.seq)? {
        return Ok(Err(BuildOutcome::Ended {
            outcome: "canceled",
            reason: "replaced",
            detail: newer,
        }));
    }
    crate::store::test_pause("before_merge_onto");
    let merged = merges::merge_onto(store, &v.latest, main_tree, entry.verified_tree(), batch)?;
    let changed = if entry.files > 0 && merged.clean() {
        store.changed_paths(main_tree, &merged.tree)?
    } else {
        vec![]
    };
    let commits = if merged.clean() {
        own_commits_for_landing(store, &v, main)?
    } else {
        vec![]
    };
    let said = message::Landing {
        message: &entry.message,
        change: &entry.change,
        version: &entry.version,
        title: &v.title,
        who: &v.who,
        labels: &v.labels,
        files: entry.files,
        commits: &commits,
    };
    Ok(Ok(Made {
        message: message::landing(&said, &changed),
        merged,
        who: v.who,
        always: false,
    }))
}

fn make_revert(
    store: &Store,
    entry: &Entry,
    main: &str,
    main_tree: &str,
    batch: &mut MergeBatch,
) -> Result<std::result::Result<Made, BuildOutcome>> {
    let Some(landing) = entry.reverts.as_deref() else {
        return err("db", format!("排队记录 {} 缺少撤回信息", entry.id));
    };
    let db = &store.db;
    let detail = json!({"main": main, "reverts": landing});
    match crate::store::landings::commit_landing(db, landing)? {
        None => {
            let mut missing = detail;
            missing["message"] = json!("主干上已经没有它说的那个提交了");
            missing["infra"] = json!(true);
            return Ok(Err(BuildOutcome::Ended {
                outcome: "rejected",
                reason: "missing",
                detail: missing,
            }));
        }
        Some(cl) if cl.reverted_by.is_some() => {
            return Ok(Err(BuildOutcome::Ended {
                outcome: "noop",
                reason: "empty",
                detail,
            }));
        }
        Some(_) => {}
    }
    let landed = store.git.commit_info(landing)?;
    let before = match landed.parents.first() {
        Some(parent) => store.git.tree_of(parent)?,
        None => store.git.empty_tree()?,
    };
    let who = initiator(store, entry.who.clone());
    let merged = store.merge_with_known_tree_batched(
        &landed.tree,
        &before,
        main_tree,
        entry.verified_tree(),
        batch,
    )?;
    let text = message::revert(
        &entry.message,
        &entry.change,
        landed.subject(),
        landing,
        &who,
    );
    Ok(Ok(Made {
        merged,
        message: text,
        who,
        always: true,
    }))
}

/// Subject lines of this directory's own commits brought in by landing `v`
/// onto `main`, oldest first.
fn own_commits_for_landing(store: &Store, v: &Version, main: &str) -> Result<Vec<String>> {
    let Some(head) = v.head.as_deref().filter(|h| !h.is_empty()) else {
        return Ok(vec![]);
    };
    if head == main || head == v.latest.base {
        return Ok(vec![]);
    }
    let Some(mut cur) = store.git.rev(head)? else {
        return Ok(vec![]);
    };
    let raw_prev = crate::store::landings::live_landed_heads_before(
        &store.db,
        &v.latest.change,
        v.latest.seq,
    )?;
    let mut prev_heads = Vec::new();
    for h in raw_prev {
        if let Some(sha) = store.git.rev(&h)? {
            prev_heads.push(sha);
        }
    }
    let check_base = v.latest.base != main && !store.git.is_ancestor(&v.latest.base, main)?;
    let mut seen = HashSet::new();
    let mut subjects = Vec::new();
    while seen.insert(cur.clone()) {
        if cur == main
            || cur == v.latest.base
            || prev_heads.iter().any(|h| h == &cur)
            || store.git.is_ancestor(&cur, main)?
            || (check_base && store.git.is_ancestor(&cur, &v.latest.base)?)
        {
            break;
        }
        let mut landed_before = false;
        for h in &prev_heads {
            if store.git.is_ancestor(&cur, h)? {
                landed_before = true;
                break;
            }
        }
        if landed_before {
            break;
        }
        let Ok(info) = store.git.commit_info(&cur) else {
            break;
        };
        if !info.trailers(crate::trailers::CATCH_UP).is_empty() {
            if let Some(p2) = info.parents.get(1)
                && store.git.tree_of(p2).ok().as_deref() == Some(info.tree.as_str())
            {
                break;
            }
        } else {
            let subject = info.subject().trim();
            if !subject.is_empty() {
                subjects.push(subject.to_string());
            }
        }
        let Some(parent) = info.parents.first() else {
            break;
        };
        cur = parent.clone();
    }
    subjects.reverse();
    Ok(subjects)
}
