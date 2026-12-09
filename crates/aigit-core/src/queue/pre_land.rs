//! Duty 4: before a landing, ask the file `hooks/pre-land` and every plugin
//! named in `aigit.preLand` (`docs/plugins/pre-land.md`).
use super::candidate::Version;
use super::runner::Entry;
use super::title;
use crate::error::Result;
use crate::hook;
use crate::names::Who;
use crate::store::{Store, one};
use serde_json::{Value, json};

/// Set for the pre-land hook, and so for whatever it starts. A command of
/// ours that waited there for the queue would wait for the runner, which
/// is waiting for the hook.
pub(crate) const IN_HOOK: &str = "AIGIT_HOOK";

/// The point before a landing, and where the plugins to ask at it are named.
pub const POINT: &str = "pre-land";

pub const KEY: &str = "aigit.preLand";

/// What a program said with its answer: why (its words, under its name),
/// the files it is about (`paths`, when it named any), and, when it said to
/// wait, whether it holds the request somewhere else and must be asked
/// before it is canceled (`ask_cancel`), and whether it will finish the
/// request on its own (`auto`).
#[derive(Debug, Default, Clone)]
pub(crate) struct Said {
    pub why: String,
    pub paths: Option<Vec<String>>,
    pub ask_cancel: bool,
    pub auto: bool,
    /// Present when refusal was caused by hook infrastructure/protocol failure
    /// rather than the hook's own decision (`docs/plugins/pre-land.md`).
    pub infra: Option<hook::InfraKind>,
}

impl Said {
    pub(crate) fn new(why: impl Into<String>) -> Said {
        Said {
            why: why.into(),
            ..Said::default()
        }
    }

    pub(crate) fn infra(kind: hook::InfraKind, why: impl Into<String>) -> Said {
        Said {
            why: why.into(),
            infra: Some(kind),
            ..Said::default()
        }
    }

    /// As it is kept with the request and said in its events: `message`,
    /// `by` (the plugin, when it was one and not the file in `hooks/`),
    /// `paths`, `ask_cancel`, and `infra`/`kind` when there are.
    pub(crate) fn detail(&self, by: &str) -> Value {
        let mut said = json!({"message": self.why});
        if !by.is_empty() {
            said["by"] = json!(by);
        }
        if let Some(paths) = &self.paths {
            said["paths"] = json!(paths);
        }
        if self.ask_cancel {
            said["ask_cancel"] = json!(true);
        }
        if self.auto {
            said["auto"] = json!(true);
        }
        if let Some(kind) = self.infra {
            said["infra"] = json!(true);
            said["kind"] = json!(kind.as_str());
        }
        said
    }
}

pub(crate) enum Decision {
    Allow,
    Deny(Said),
    Pending(Said),
    Canceled,
}

/// Result of asking the `pre-land` chain for one candidate.
pub(super) struct AskOutcome {
    pub decision: Decision,
    /// Plugin that gave `decision` ("" for `hooks/pre-land`, or when all allowed).
    pub by: String,
    /// Plugins that answered `Allow` before `decision` (so each updates its own holder row).
    pub allowed: Vec<String>,
}

/// Ask about one exact candidate, which turns the tree of main (`trees[0]`)
/// into `trees[1]`: the file `hooks/pre-land`, then every plugin named in
/// `aigit.preLand`, one after the other until one does not allow.
///
/// Nobody to ask: allow. A program that is named and not there, cannot be
/// started, crashes or takes too long: deny.
#[allow(clippy::too_many_arguments)]
pub(super) fn ask_hook(
    store: &Store,
    e: &Entry,
    v: &Version,
    made_who: &Who,
    main: &str,
    candidate: &str,
    trees: [&str; 2],
    extra: &Value,
) -> Result<AskOutcome> {
    let asked = hook::programs(store, POINT, KEY)?;
    if asked.is_empty() {
        return Ok(AskOutcome {
            decision: Decision::Allow,
            by: String::new(),
            allowed: vec![],
        });
    }
    let [main_tree, tree] = trees;
    let paths = store.changed_paths(main_tree, tree)?;
    let machine = store.machine_id()?;
    store.git.rest(); // a hook may run for a long time
    let mut input = json!({
        "stage": "land", "entry": e.id, "kind": e.kind.as_str(), "attempt": e.attempts + 1,
        "machine": machine,
        "who": made_who.to_json(),
        "change": {
            "id": e.change, "title": title(&store.db, &e.change)?,
            "name": v.who.name, "who": v.who.to_json(), "labels": v.labels,
        },
        "version": e.version, "base": v.latest.base, "main": main,
        "candidate": candidate, "tree": tree, "paths": paths,
    });
    // What it takes back, for a request that does.
    for (k, val) in extra.as_object().into_iter().flatten() {
        input[k] = val.clone();
    }
    let input = input.to_string();
    let mut allowed = vec![];
    for program in &asked {
        // What a plugin says is passed on under its name; the file in
        // `hooks/` speaks for itself, as it did when it was the only one.
        // Canceled meanwhile: nobody wants the answer any more.
        let stop = || {
            let sql = "SELECT state FROM queue WHERE id=?1";
            let state: Option<String> = one(&store.db, sql, [e.id])?;
            Ok(state.as_deref() != Some("asking"))
        };
        let scratch = format!("hook-{}", e.id);
        match ask_one(store, program, &input, &scratch, &stop)? {
            Decision::Allow => {
                allowed.push(program.name.clone());
            }
            decision => {
                return Ok(AskOutcome {
                    decision,
                    by: program.name.clone(),
                    allowed,
                });
            }
        }
    }
    Ok(AskOutcome {
        decision: Decision::Allow,
        by: String::new(),
        allowed,
    })
}

/// Ask one program at the point `pre-land`. `input` is what it reads;
/// `scratch` names its files in `tmp/`; `stop` says when the answer is no
/// longer wanted. What it says is passed on under its name; the file in
/// `hooks/` speaks for itself, as it did when it was the only one.
pub(super) fn ask_one(
    store: &Store,
    program: &hook::Program,
    input: &str,
    scratch: &str,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Decision> {
    let named = |mut said: Said| {
        said.why = match (program.name.is_empty(), said.why.is_empty()) {
            (true, _) => said.why,
            (false, true) => program.shown(POINT),
            (false, false) => format!("{}：{}", program.shown(POINT), said.why),
        };
        said
    };
    Ok(match answer(store, program, input, scratch, stop)? {
        Decision::Deny(said) => Decision::Deny(named(said)),
        Decision::Pending(said) => Decision::Pending(named(said)),
        other => other,
    })
}

/// What one program answers, read as `docs/plugins/pre-land.md` says.
fn answer(
    store: &Store,
    program: &hook::Program,
    input: &str,
    scratch: &str,
    stop: &dyn Fn() -> Result<bool>,
) -> Result<Decision> {
    let deny = |why: String| Ok(Decision::Deny(Said::new(why)));
    let infra_deny =
        |kind: hook::InfraKind, why: String| Ok(Decision::Deny(Said::infra(kind, why)));
    let mut cmd = match program.command(POINT, hook::Called::PreLand, &hook::Places::of(store)) {
        Ok(cmd) => cmd,
        Err(why) => return infra_deny(why.kind, why.message),
    };
    cmd.current_dir(&store.dir);
    let limit = store.config_secs("aigit.hookTimeout", 3600);
    let scratch = hook::scratch(&store.dir, scratch)?;
    let (status, stdout, stderr) = match hook::run(cmd, &scratch, input, limit, stop)? {
        hook::Ran::Exited {
            status,
            stdout,
            stderr,
        } => (status, stdout, stderr),
        hook::Ran::NoStart(err) => {
            return infra_deny(hook::InfraKind::Spawn, format!("hook 无法启动：{err}"));
        }
        hook::Ran::Timeout => return infra_deny(hook::InfraKind::Timeout, "hook 超时".to_string()),
        hook::Ran::Flood => {
            let max = hook::OUTPUT_MAX >> 20;
            return infra_deny(
                hook::InfraKind::Flood,
                format!("hook 的输出超过 {max} MB，已终止"),
            );
        }
        hook::Ran::Stopped => return Ok(Decision::Canceled),
    };
    // An answer in JSON says what it decides. One that says something else
    // than the three answers is not taken for any of them: it is refused,
    // and so is "allow" or "pending" from a program that failed.
    let mut bad_answer = false;
    if let Some(parsed) = parse_json_reply(&stdout, status.success()) {
        match parsed {
            JsonReply::Decided(decision) => return Ok(decision),
            JsonReply::FailedAllowOrPending => bad_answer = true,
        }
    }
    if status.success() {
        return Ok(Decision::Allow);
    }
    let mut why = format!("{}\n{}", stderr.trim(), stdout.trim())
        .trim()
        .to_string();
    if why.is_empty() {
        why = format!("hook 不放行（{status}）");
    }
    let why = hook::tail(&why, 4000);
    if bad_answer {
        infra_deny(hook::InfraKind::BadAnswer, why)
    } else {
        deny(why)
    }
}

enum JsonReply {
    Decided(Decision),
    FailedAllowOrPending,
}

fn parse_json_reply(stdout: &str, ok_exit: bool) -> Option<JsonReply> {
    let reply @ Value::Object(_) = serde_json::from_str::<Value>(stdout.trim()).ok()? else {
        return None;
    };
    let decision = reply.get("decision")?;
    let paths = match reply.get("paths") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) if list.iter().all(Value::is_string) => Some(
            list.iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect(),
        ),
        Some(other) => {
            let text = format!("hook 的回答里 paths 是 {other}，要是文件名的列表，按不放行");
            return Some(JsonReply::Decided(Decision::Deny(Said::infra(
                hook::InfraKind::BadAnswer,
                text,
            ))));
        }
    };
    let infra = (reply["infra"] == true).then_some(hook::InfraKind::Infra);
    let said = Said {
        why: reply["reason"].as_str().unwrap_or("").to_string(),
        paths,
        ask_cancel: reply["ask_cancel"] == true,
        auto: reply["auto"] == true,
        infra: None,
    };
    Some(match decision.as_str() {
        Some("allow") if ok_exit => JsonReply::Decided(Decision::Allow),
        Some("pending") if ok_exit => JsonReply::Decided(Decision::Pending(said)),
        Some("deny") => JsonReply::Decided(Decision::Deny(Said {
            ask_cancel: false,
            auto: false,
            infra,
            ..said
        })),
        Some("allow" | "pending") => JsonReply::FailedAllowOrPending,
        _ => {
            let text = format!(
                "hook 的回答里 decision 是 {decision}，只认 allow、deny、pending，按不放行"
            );
            JsonReply::Decided(Decision::Deny(Said::infra(
                hook::InfraKind::BadAnswer,
                text,
            )))
        }
    })
}
