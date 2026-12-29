use crate::card::{Card, Cards, Plan};
use crate::state::{Close, State};
use aigit_plugin_kit::{Error, Result, aigit, center, git::Git, hash::sha256_hex};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};

#[derive(Deserialize, Serialize)]
pub struct Turn {
    pub agent: String,
    pub session: String,
    pub dir: String,
    pub start: i64,
    pub end: Option<i64>,
    pub last_seen: Option<i64>,
    pub state: String,
    pub text: Option<String>,
    pub reply: Option<String>,
    /// 到什么时候为止，还没结束的是 None。
    #[serde(skip)]
    until: Option<i64>,
}

impl Turn {
    pub fn identity(&self) -> String {
        format!("{}/{}", self.agent, self.session)
    }
    fn open(&self) -> bool {
        matches!(self.state.as_str(), "running" | "waiting")
    }
}

#[derive(Default)]
pub struct History {
    pub turns: Vec<Turn>,
    pub available: bool,
}

/// 没看到结束的请求，到同一会话的下一次请求开始为止。`last_seen` 是整个会话最近的动静，只能当上限。
fn settle(turns: &mut [Turn]) {
    let mut next = HashMap::new();
    turns.sort_by_key(|t| t.start);
    for t in turns.iter_mut().rev() {
        let after = next.insert(t.identity(), t.start);
        t.until = t.end.or_else(|| {
            let seen = t.last_seen.unwrap_or(t.start).max(t.start);
            (!t.open()).then(|| after.map_or(seen, |start| start.min(seen)))
        });
    }
}

impl History {
    pub fn read(dir: &Path) -> Self {
        if let Some((true, answer)) = aigit::json(dir, &["agent", "turns", "--json"])
            && let Ok(mut turns) = serde_json::from_value::<Vec<Turn>>(answer["turns"].clone())
        {
            settle(&mut turns);
            return Self {
                turns,
                available: true,
            };
        }
        eprintln!("请求记录不可用，无法补全原话和回复");
        Self::default()
    }

    pub fn collect(&self, git: &Git, dir: &Path, cards: &mut Cards) -> Result<()> {
        self.changes(git, dir, cards, None)?;
        for card in &mut cards.items {
            if card.machine.is_some() {
                continue;
            }
            if !card.ephemeral {
                card.turns = self
                    .turns
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| {
                        card.owns(Some(&t.identity()), &t.dir)
                            && t.until.is_none_or(|end| end >= card.start)
                            && card.end.is_none_or(|end| t.start <= end)
                    })
                    .map(|(i, _)| i)
                    .collect();
            }
            for &i in &card.turns {
                let t = &self.turns[i];
                card.last = card.last.max(t.until.or(t.last_seen).unwrap_or(t.start));
            }
        }
        Ok(())
    }

    // 请求开头只对当前卡和新开的卡算文件，跳过自动卡、落地和老卡的差异。
    pub fn changes(
        &self,
        git: &Git,
        dir: &Path,
        cards: &mut Cards,
        opening: Option<(usize, i64)>,
    ) -> Result<()> {
        let fields = if opening.is_some() {
            json!(["dir", "versions"])
        } else {
            json!(["dir", "versions", "landings"])
        };
        let answer = center::request(dir, &json!({"op":"changes","all":true,"with":fields}))?;
        let changes: Vec<Change> = serde_json::from_value(answer["changes"].clone())?;
        let mut batches = HashMap::new();
        let mut auto = HashMap::new();
        for change in &changes {
            let path = change
                .dir
                .as_ref()
                .and_then(|dir| dir.path.as_deref())
                .unwrap_or("");
            for version in &change.versions {
                let agent = version.who.agent.as_deref();
                if agent.is_none() && path.is_empty() {
                    continue;
                }
                let at = version.created;
                if opening
                    .is_some_and(|(current, since)| at < cards.items[current].start.min(since))
                {
                    continue;
                }
                let index = cards
                    .owned(agent, path, |c| {
                        c.start <= at && self.closes(c).is_none_or(|end| at <= end)
                    })
                    .or_else(|| {
                        if opening.is_none() {
                            self.automatic(cards, &mut auto, agent, path, at, &version.base)
                        } else {
                            None
                        }
                    });
                let Some(index) = index else { continue };
                if let Some((current, since)) = opening
                    && current != index
                    && (!cards.items[index].active() || cards.items[index].start <= since)
                {
                    continue;
                }
                let card = &mut cards.items[index];
                card.last = card.last.max(at);
                let mut landed = false;
                for landing in change
                    .landings
                    .iter()
                    .filter(|l| l.version == version.commit)
                {
                    card.landed.push(landing.main_commit.clone());
                    if landing.live {
                        card.live_landings.push(landing.main_commit.clone());
                        landed = true;
                    }
                }
                if !landed
                    && change.state == "open"
                    && change
                        .versions
                        .last()
                        .is_some_and(|v| v.commit == version.commit)
                {
                    card.pending.push(change.id.clone());
                }
                batches.insert(version.commit.as_str(), (index, version.base.as_str()));
            }
        }
        diff(git, &batches, cards)?;
        for card in &mut cards.items {
            card.actual.sort();
            card.actual.dedup();
            if card.machine.is_none() {
                card.actual_total = card.actual.len()
            }
        }
        Ok(())
    }

    /// 卡名下的改动算到什么时候。写完结果，这一轮收尾时才落地，落地的那一版比回合结束还晚，
    /// 所以算到这个会话的下一次请求之前。同一轮里又开了新卡的，新卡排在前面，先归它。
    fn closes(&self, card: &Card) -> Option<i64> {
        let end = card.end?;
        let mut later = self
            .turns
            .iter()
            .rev()
            .filter(|t| card.owns(Some(&t.identity()), &t.dir))
            .peekable();
        let mut next = None;
        while let Some(t) = later.next_if(|t| t.start > end) {
            next = Some(t.start - 1);
        }
        // 没有请求记录的会话，只能信卡上的时间。
        later.peek().map_or(Some(end), |_| next)
    }

    fn automatic(
        &self,
        cards: &mut Cards,
        auto: &mut HashMap<usize, usize>,
        agent: Option<&str>,
        dir: &str,
        at: i64,
        base: &str,
    ) -> Option<usize> {
        let (i, t) = self.turns.iter().enumerate().rev().find(|(_, t)| {
            t.start <= at
                && t.until.is_none_or(|end| at <= end)
                && agent.map_or(t.dir == dir, |id| t.identity() == id)
        })?;
        Some(*auto.entry(i).or_insert_with(|| {
            let ordinal = self.turns[..i]
                .iter()
                .filter(|other| other.start == t.start && other.identity() == t.identity())
                .count();
            let id = sha256_hex(format!("{}/{}/{}", t.identity(), t.start, ordinal).as_bytes());
            let mut card = Card::new(
                id[..8].into(),
                Plan {
                    goal: t.text.clone(),
                    ..Plan::default()
                },
                Some(t.identity()),
                t.dir.clone(),
                base.into(),
                t.start,
            );
            card.auto = true;
            card.ephemeral = true;
            card.turns.push(i);
            if !t.open() {
                card.state = State::Closed(Close::Done);
                card.end = t.until;
            }
            cards.items.push(card);
            cards.items.len() - 1
        }))
    }

    /// 做这张派出去的卡的会话。刚开工、还没记过版本时，卡上还没写它。
    pub fn worker(&self, card: &Card) -> Option<String> {
        card.agent.clone().or_else(|| {
            let to = card.plan.to.as_ref()?;
            let turn = self
                .turns
                .iter()
                .rfind(|t| t.dir == card.dir && t.agent == *to && t.start >= card.start)?;
            Some(turn.identity())
        })
    }

    pub fn detail(&self, card: &Card) -> Value {
        let mut value = card.public();
        let turns = card
            .turns
            .iter()
            .map(|&i| &self.turns[i])
            .collect::<Vec<_>>();
        let reply = turns.iter().rev().find_map(|t| t.reply.as_ref());
        value["auto"] = json!(card.auto);
        value["last"] = json!(card.last);
        value["machine"] = json!(card.machine);
        value["actual_total"] = json!(card.actual_total);
        value["actual"] = json!(card.actual);
        value["pending"] = json!(card.pending);
        value["landed"] = json!(card.landed);
        value["live_landings"] = json!(card.live_landings);
        value["requests"] = json!(
            turns
                .iter()
                .map(|t| json!({"start":t.start,"text":t.text,"reply":t.reply}))
                .collect::<Vec<_>>()
        );
        value["reply"] = json!(reply);
        value["turns_available"] = json!(self.available && card.machine.is_none());
        if card.from_reply {
            value["result_from"] = json!("reply");
        }
        if card.result.is_none() && reply.is_some() {
            value["result"] = json!(reply);
            value["result_from"] = json!("reply");
        }
        value
    }
}

#[derive(Deserialize)]
struct Change {
    id: String,
    state: String,
    dir: Option<Directory>,
    versions: Vec<Version>,
    #[serde(default)]
    landings: Vec<Landing>,
}
#[derive(Deserialize)]
struct Directory {
    // 同步无目录改动时，dir 只记录来源机器。
    path: Option<String>,
}

#[test]
fn synced_change_without_a_worktree_has_no_path() {
    let change: Change = serde_json::from_value(json!({
        "id": "98f021d6", "state": "closed", "versions": [],
        "dir": {"attached": false, "gone": true, "machine": "other"}
    }))
    .unwrap();
    assert!(change.dir.unwrap().path.is_none());
}

#[derive(Deserialize)]
struct Version {
    commit: String,
    base: String,
    created: i64,
    who: Who,
}
#[derive(Deserialize)]
struct Who {
    agent: Option<String>,
}
#[derive(Deserialize)]
struct Landing {
    version: String,
    main_commit: String,
    live: bool,
}

fn diff(git: &Git, batches: &HashMap<&str, (usize, &str)>, cards: &mut Cards) -> Result<()> {
    if batches.is_empty() {
        return Ok(());
    }
    // diff-tree --stdin 把每个版本的提交号放在它的文件列表前。
    let mut input = String::new();
    for (commit, (_, base)) in batches {
        input.push_str(&format!("{commit} {base}\n"));
    }
    let out = git
        .run_input(
            &[
                "diff-tree",
                "--stdin",
                "--name-only",
                "--no-renames",
                "-r",
                "-z",
            ],
            Some(input.as_bytes()),
        )?
        .checked(|| "读取版本差异".into())?;
    let mut current = None;
    for part in out.stdout.split(|&b| b == 0).filter(|s| !s.is_empty()) {
        let name = String::from_utf8_lossy(part);
        if let Some(&(index, _)) = batches.get(name.as_ref()) {
            current = Some(index);
        } else {
            let index = current.ok_or_else(|| Error::new("git", "版本差异缺少提交号"))?;
            cards.items[index].actual.push(name.into_owned());
        }
    }
    Ok(())
}
