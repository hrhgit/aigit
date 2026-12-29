//! 自动收集：隔一阵问一遍各插件的情况，把反复出现的攒成候选。只提候选，不自己建问题。
//!
//! 收三种：时好时坏的测试；一周内出现三次、或挂了一天以上的警报；答不上情况的插件。

use aigit_plugin_kit::{
    Error, Result,
    aigit::{self, PluginLocator},
    err, fsutil,
    git::Git,
    now, snapshot,
    tell::{TellAction, TellRecipient, TellReq, TellTarget, send_tell},
    util::{fnv1a64, for_each_parallel},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const EVERY: i64 = 10 * 60;
const DAY: i64 = 86_400;
const OFTEN: usize = 3;
const KEEP: i64 = 30 * DAY;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Flaky,
    Alarm,
    Error,
}

/// 同一件事历次出现攒在一起。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Signal {
    kind: Kind,
    what: String,
    /// 每次从什么时候开始。
    starts: Vec<i64>,
    last: i64,
    active: bool,
    #[serde(default)]
    told: bool,
    /// 不值得记，或者已经记成问题，不再提。
    #[serde(default)]
    done: bool,
}

impl Signal {
    fn worth(&self, now: i64) -> bool {
        let recent = self.starts.iter().filter(|s| now - **s <= 7 * DAY).count();
        let long = self.active && self.starts.last().is_some_and(|s| now - s >= DAY);
        !self.done && (self.kind == Kind::Flaky || recent >= OFTEN || long)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    version: u32,
    checked: i64,
    signals: BTreeMap<String, Signal>,
}

/// 这一次看到的一件事。
struct Sight {
    key: String,
    kind: Kind,
    what: String,
    /// 插件说的开始时间；不知道的按“上次没看到、这次看到了”算一次新的。
    since: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: String,
    pub kind: Kind,
    pub what: String,
    pub times: usize,
    pub first: i64,
    pub last: i64,
}

impl State {
    fn absorb(&mut self, sights: Vec<Sight>, now: i64) {
        let mut before = BTreeMap::new();
        for (id, signal) in &mut self.signals {
            before.insert(id.clone(), std::mem::take(&mut signal.active));
        }
        for sight in sights {
            let id = format!("{:016x}", fnv1a64(sight.key.as_bytes()))[..6].to_string();
            let was = before.get(&id).copied().unwrap_or(false);
            let signal = self.signals.entry(id).or_insert_with(|| Signal {
                kind: sight.kind,
                what: String::new(),
                starts: vec![],
                last: now,
                active: false,
                told: false,
                done: false,
            });
            match sight.since {
                Some(since) if !signal.starts.contains(&since) => signal.starts.push(since),
                None if !was => signal.starts.push(now),
                _ => {}
            }
            signal.what = sight.what;
            signal.last = now;
            signal.active = true;
        }
        self.signals.retain(|_, s| now - s.last <= KEEP);
        for signal in self.signals.values_mut() {
            let newest = signal.starts.iter().copied().max();
            signal
                .starts
                .retain(|s| now - s <= KEEP || Some(*s) == newest);
            signal.starts.sort_unstable();
        }
    }

    fn candidates(&self, now: i64) -> Vec<Candidate> {
        let of = |(id, s): (&String, &Signal)| Candidate {
            id: id.clone(),
            kind: s.kind,
            what: s.what.clone(),
            times: s.starts.len(),
            first: s.starts.first().copied().unwrap_or(s.last),
            last: s.last,
        };
        let worth = self.signals.iter().filter(|(_, s)| s.worth(now));
        worth.map(of).collect()
    }
}

fn file(git: &Git) -> PathBuf {
    git.data_dir.join("issue/state.json")
}

fn read(git: &Git) -> Result<State> {
    let bytes = match std::fs::read(file(git)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(State::default()),
        Err(e) => return Err(e.into()),
    };
    let state: State = serde_json::from_slice(&bytes)?;
    if state.version != 1 {
        return err("format", format!("读不懂 {}", file(git).display()));
    }
    Ok(state)
}

fn update<T>(git: &Git, change: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
    let path = file(git);
    std::fs::create_dir_all(git.data_dir.join("issue"))?;
    let _lock = fsutil::lock_exclusive(&path.with_extension("lock"))?;
    let mut state = read(git)?;
    let said = change(&mut state)?;
    state.version = 1;
    fsutil::write_atomic(&path, &serde_json::to_vec_pretty(&state)?, false, false)?;
    Ok(said)
}

pub fn candidates(git: &Git) -> Result<Vec<Candidate>> {
    Ok(read(git)?.candidates(now()))
}

/// 记成问题了，或者不值得记：以后不再提。给出它原来说的话。
pub fn settle(git: &Git, id: &str) -> Result<String> {
    update(git, |state| match state.signals.get_mut(id) {
        Some(signal) => {
            signal.done = true;
            Ok(signal.what.clone())
        }
        None => err("not_found", format!("没有候选 {id}")),
    })
}

pub fn what(git: &Git, id: &str) -> Result<String> {
    match read(git)?.signals.get(id) {
        Some(signal) => Ok(signal.what.clone()),
        None => err("not_found", format!("没有候选 {id}")),
    }
}

/// 后台底座每分钟叫一次，够十分钟才真的问一遍。
pub fn tick(git: &Git, start: &Path) -> Result<()> {
    if !git.config_bool("aigit-issue.collect", true)? || now() - read(git)?.checked < EVERY {
        return Ok(());
    }
    look(git, start)
}

pub fn look(git: &Git, start: &Path) -> Result<()> {
    let names: BTreeSet<_> = git.config_all("aigit.status")?.into_iter().collect();
    let locator = std::cell::LazyCell::new(|| PluginLocator::load(git));
    let mut sights = Vec::new();
    let mut pending = Vec::new();
    for name in names {
        let dir = git.data_dir.join(&name);
        if dir.join(snapshot::FILE).is_file()
            && let Some(exe) = locator.find(&name)
            && let Some(answer) = snapshot::read(git, &dir, &exe)
        {
            sights.extend(read_status(&name, Some((true, answer))));
        } else {
            pending.push(name);
        }
    }
    // 与总状态查询一样只要警报摘要，同时保留 test 的 failures。
    let results = Mutex::new(sights);
    for_each_parallel(&pending, |name| {
        let mut cmd = aigit::command(start);
        cmd.args([name.as_str(), "status", "--json"])
            .env("AIGIT_IN_PLUGIN_STATUS", "1");
        let said = aigit::output(&mut cmd, None).map(|out| {
            (
                out.status.success(),
                serde_json::from_slice(&out.stdout).unwrap_or_default(),
            )
        });
        let items = read_status(name, said);
        results.lock().unwrap().extend(items);
    });
    let sights = results.into_inner().unwrap();
    let now = now();
    update(git, |state| {
        state.absorb(sights, now);
        state.checked = now;
        Ok(())
    })
}

fn read_status(name: &str, said: Option<(bool, Value)>) -> Vec<Sight> {
    let said = match said {
        Some((true, said)) if said["ok"] != false => said,
        other => {
            let why = other.map(|(_, said)| said).unwrap_or_default();
            let why = why["message"].as_str().unwrap_or("没有回答").to_string();
            return vec![Sight {
                key: format!("error/{name}"),
                kind: Kind::Error,
                what: format!("aigit {name} 答不上自己的情况：{why}"),
                since: None,
            }];
        }
    };
    let list = |field: &str| said[field].as_array().map_or(&[][..], Vec::as_slice);
    let mut out = vec![];
    for alarm in list("alarms") {
        let kind = alarm["kind"].as_str().unwrap_or_default();
        out.push(Sight {
            key: format!("alarm/{name}/{kind}"),
            kind: Kind::Alarm,
            what: format!(
                "aigit {name} 的警报：{}",
                alarm["text"].as_str().unwrap_or(kind)
            ),
            since: alarm["since"].as_i64(),
        });
    }
    // 只有 aigit-test 给 failures，时好时坏的写成 flaky。
    for failure in list("failures").iter().filter(|f| f["state"] == "flaky") {
        let block = failure["block"].as_str().unwrap_or_default();
        let tests: Vec<&str> = failure["failed_tests"]
            .as_array()
            .map(|all| all.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let which = if tests.is_empty() {
            block.to_string()
        } else {
            tests.join("、")
        };
        out.push(Sight {
            key: format!("flaky/{name}/{which}"),
            kind: Kind::Flaky,
            what: format!("测试时好时坏：{which}"),
            since: failure["updated_at"].as_i64(),
        });
    }
    out
}

/// 有改动落地了：还没提过的候选交给做它的 agent，等它这一轮做完时看到。只提一次。
pub fn on_events(git: &Git, start: &Path, input: &str) -> Result<()> {
    if !git.config_bool("aigit-issue.tell", true)? {
        return Ok(());
    }
    let change = input
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["kind"] == "landed")
        .filter_map(|event| event["change"].as_str().map(str::to_string))
        .next_back();
    let Some(change) = change else { return Ok(()) };
    let fresh = |state: &State| -> Vec<Candidate> {
        let all = state.candidates(now()).into_iter();
        all.filter(|c| !state.signals[&c.id].told).collect()
    };
    if fresh(&read(git)?).is_empty() {
        return Ok(());
    }
    update(git, |state| {
        let list = fresh(state);
        if list.is_empty() {
            return Ok(());
        }
        let report = send_tell(
            start,
            &TellReq {
                target: TellTarget::Change(&change),
                key: "aigit-issue:candidates",
                action: TellAction::Say {
                    to: TellRecipient::Responsible,
                    text: &offer(&list),
                    todo: true,
                    paths: &[],
                    version: None,
                    main: None,
                },
            },
        );
        // 没送到就留着，下次落地再试。
        if report.outcome.is_ok() {
            for one in list {
                if let Some(signal) = state.signals.get_mut(&one.id) {
                    signal.told = true;
                }
            }
        }
        Ok(())
    })
}

fn offer(list: &[Candidate]) -> String {
    let lines: Vec<String> = list.iter().map(line).collect();
    format!(
        "这几天反复出现、还没记成问题的：\n{}\n先运行 aigit issue list 看有没有记过。值得记：aigit issue new <英文短名> --from <候选号> --area <哪一块> --title <一句话>。已经记过：aigit issue seen <问题> --from <候选号>。不值得：aigit issue skip <候选号>。不用现在修，这几条只提这一次。",
        lines.join("\n")
    )
}

pub fn line(c: &Candidate) -> String {
    format!("  {}  {}（{} 次）", c.id, first_line(&c.what), c.times)
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

pub fn registration(git: &Git) -> Result<Value> {
    let found = git.check_points("issue", &[aigit::Point::OnEvent], "aigit issue install")?;
    let installed = found.complete && aigit_plugin_kit::daemon::is_registered(git, "issue")?;
    Ok(
        json!({"ok": true, "installed": installed, "registration": found.to_json(),
              "alarms": [], "held": []}),
    )
}

pub fn register(git: &Git, on: bool) -> Result<Value> {
    let said = aigit::set_registered_points_with_events(
        &git.common_dir,
        "issue",
        &[aigit::Point::OnEvent],
        &["landed"],
        on,
    )?;
    let ticking = aigit_plugin_kit::daemon::register(git, "issue", on)?;
    if said["ok"] == false {
        return Err(Error::new("plugin", said.to_string()));
    }
    Ok(json!({"ok": true, "installed": on, "changed": ticking || said["changed"] == true}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: i64 = 1_800_000_000;

    fn alarm(since: i64) -> Vec<Sight> {
        read_status(
            "disk",
            Some((
                true,
                json!({"ok": true, "alarms": [{"kind": "full", "text": "满了", "since": since}]}),
            )),
        )
    }

    fn worth(state: &State, now: i64) -> usize {
        state.candidates(now).len()
    }

    #[test]
    fn an_alarm_counts_once_per_start_and_needs_three_in_a_week() {
        let mut state = State::default();
        for since in [T, T, T + 100] {
            state.absorb(alarm(since), T + 200);
        }
        assert_eq!(worth(&state, T + 200), 0, "同一次警报看到几遍只算一次");
        state.absorb(alarm(T + 300), T + 400);
        assert_eq!(state.candidates(T + 400)[0].times, 3);
        state.absorb(vec![], T + 500);
        assert_eq!(worth(&state, T + 6 * DAY), 1);
        assert_eq!(worth(&state, T + 9 * DAY), 0, "过了一周就不算频繁");
    }

    #[test]
    fn an_alarm_left_for_a_day_counts_only_while_it_lasts() {
        let mut state = State::default();
        state.absorb(alarm(T), T + DAY);
        assert_eq!(worth(&state, T + DAY), 1);
        state.absorb(vec![], T + DAY + 1);
        assert_eq!(worth(&state, T + DAY + 1), 0);
    }

    #[test]
    fn a_silent_plugin_counts_each_time_it_breaks_again() {
        let mut state = State::default();
        for (n, broken) in [true, true, false, true, false, true]
            .into_iter()
            .enumerate()
        {
            let sights = if broken {
                read_status("web", None)
            } else {
                vec![]
            };
            state.absorb(sights, T + n as i64);
        }
        assert_eq!(state.candidates(T + 6)[0].times, 3);
    }

    #[test]
    fn a_flaky_test_is_offered_at_once_and_never_after_it_is_settled() {
        let said = json!({"ok": true, "failures": [
            {"block": "all", "state": "flaky", "failed_tests": ["a::b"], "updated_at": T},
            {"block": "x", "state": "failing", "failed_tests": ["c"], "updated_at": T}]});
        let mut state = State::default();
        state.absorb(read_status("test", Some((true, said.clone()))), T);
        let all = state.candidates(T);
        assert_eq!(all.len(), 1, "一直失败的由 aigit-test 自己管");
        assert!(all[0].what.contains("a::b"));
        state.signals.get_mut(&all[0].id).unwrap().done = true;
        state.absorb(read_status("test", Some((true, said))), T + 9);
        assert_eq!(worth(&state, T + 9), 0);
    }
}
