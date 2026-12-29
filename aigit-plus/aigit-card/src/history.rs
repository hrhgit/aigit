mod changes;
mod owners;
mod turns;

use crate::card::{Card, Cards, Plan};
use crate::delivery::Delivery;
use crate::handoff::Transfer;
use crate::state::{Close, State};
use aigit_plugin_kit::{
    Error, Result,
    git::{self, Git},
    hash::sha256_hex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LandingState {
    Live,
    Missing,
    Reverted,
    Parked,
}

#[derive(Default, Serialize, Deserialize)]
pub struct TrunkState {
    main: Option<String>,
    reverted: HashSet<String>,
    parked: HashSet<String>,
}

impl TrunkState {
    pub fn read(git: &Git) -> Result<Self> {
        let Some(main) = git.commit(git::MAIN_REF)? else {
            return Ok(Self::default());
        };
        Self::at(git, &main)
    }

    fn at(git: &Git, main: &str) -> Result<Self> {
        if let Some(state) = changes::cached::<Self>(git, "trunk")
            && state.main.as_deref() == Some(main)
        {
            return Ok(state);
        }
        let out = git.checked(&[
            "log",
            "--topo-order",
            "--reverse",
            "-z",
            "--format=%B",
            "--extended-regexp",
            "--grep=^Aigit-(Park|Unpark|Revert): ",
            main,
        ])?;
        let mut reverted = HashSet::new();
        let mut active_parks: HashMap<String, Vec<String>> = HashMap::new();
        for msg in out.records() {
            for oid in git::trailers(&msg, "Aigit-Revert") {
                reverted.insert(oid);
            }
            if let Some(id) = git::trailers(&msg, "Aigit-Park").pop() {
                let oids = git::trailers(&msg, "Aigit-Parked");
                if !oids.is_empty() {
                    active_parks.insert(id, oids);
                }
            }
            if let Some(id) = git::trailers(&msg, "Aigit-Unpark").pop() {
                active_parks.remove(&id);
            }
        }
        let parked = active_parks.into_values().flatten().collect();
        let state = Self {
            main: Some(main.to_owned()),
            reverted,
            parked,
        };
        changes::save(git, "trunk", &state);
        Ok(state)
    }

    pub fn is_parked(&self, commit: &str) -> bool {
        self.parked.contains(commit)
    }

    pub fn status(&self, git: &Git, commit: &str) -> Result<LandingState> {
        let Some(main) = self.main.as_deref() else {
            return Ok(LandingState::Missing);
        };
        if !git.is_reachable_ancestor(commit, main)? {
            return Ok(LandingState::Missing);
        }
        if self.reverted.contains(commit) {
            return Ok(LandingState::Reverted);
        }
        if self.parked.contains(commit) {
            return Ok(LandingState::Parked);
        }
        Ok(LandingState::Live)
    }

    /// 换机后原始落地仍是交付记录。只有主干上同一版本的新落地才能替代它。
    pub fn has_relanding(&self, git: &Git, version: &str) -> Result<bool> {
        let Some(main) = self.main.as_deref() else {
            return Ok(false);
        };
        let pattern = format!("Aigit-Version: {version}");
        let out = git.checked(&[
            "log",
            "-z",
            "--format=%H%n%B",
            "--fixed-strings",
            "--grep",
            &pattern,
            main,
        ])?;
        Ok(out.records().iter().any(|entry| {
            entry.split_once('\n').is_some_and(|(oid, message)| {
                !self.reverted.contains(oid)
                    && !self.parked.contains(oid)
                    && !git::trailers(message, "Aigit-Change").is_empty()
                    && git::trailers(message, "Aigit-Version").as_slice() == [version]
                    && ["Aigit-Revert", "Aigit-Rollback", "Aigit-Rollback-Upto"]
                        .into_iter()
                        .all(|key| git::trailers(message, key).is_empty())
            })
        }))
    }
}

enum Scope {
    Full,
    LandingsOnly,
    Opening(usize, i64),
}

enum Attribution {
    Card(usize),
    Ambiguous,
    Unclaimed,
}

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
    pub revision: String,
    by_session: HashMap<String, Vec<usize>>,
    by_dir: HashMap<String, Vec<usize>>,
    snapshot: RefCell<Option<Rc<changes::Snapshot>>>,
}

/// 没看到结束的请求，到同一会话的下一次请求开始为止。`last_seen` 是整个会话最近的动静，只能当上限。
fn settle(turns: &mut [Turn]) {
    let mut next = HashMap::new();
    turns.sort_by(|a, b| (a.start, &a.agent, &a.session).cmp(&(b.start, &b.agent, &b.session)));
    for t in turns.iter_mut().rev() {
        let after = next.insert(t.identity(), t.start);
        t.until = t.end.or_else(|| {
            let seen = t.last_seen.unwrap_or(t.start).max(t.start);
            (!t.open()).then(|| after.map_or(seen, |start| start.min(seen)))
        });
    }
}

impl History {
    pub fn collect(&self, git: &Git, dir: &Path, cards: &mut Cards) -> Result<()> {
        self.changes_impl(git, dir, cards, Scope::Full)?;
        for card in &mut cards.items {
            if card.machine.is_some() {
                continue;
            }
            if !card.ephemeral {
                let candidates = match &card.agent {
                    Some(id) => self.by_session.get(id),
                    None => self.by_dir.get(&card.dir),
                };
                card.turns = candidates
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&i| {
                        let t = &self.turns[i];
                        card.plan.on.is_none()
                            && (card.agent.is_some() || !card.dir.is_empty())
                            && t.until.is_none_or(|end| end >= card.start)
                            && card.end.is_none_or(|end| t.start <= end)
                    })
                    .collect();
            }
            for &i in &card.turns {
                let t = &self.turns[i];
                card.last = card.last.max(t.until.or(t.last_seen).unwrap_or(t.start));
            }
        }
        Ok(())
    }

    /// 只算各卡名下的未落地改动与落地提交（跳过文件差异和临时自动卡），供收场与放行共用。
    pub fn collect_landings(&self, git: &Git, dir: &Path, cards: &mut Cards) -> Result<()> {
        self.changes_impl(git, dir, cards, Scope::LandingsOnly)
    }

    // 请求开头只对当前卡和新开的卡算文件，跳过自动卡、落地和老卡的差异。
    pub fn changes(
        &self,
        git: &Git,
        dir: &Path,
        cards: &mut Cards,
        opening: Option<(usize, i64)>,
    ) -> Result<()> {
        let scope = match opening {
            Some((current, since)) => Scope::Opening(current, since),
            None => Scope::Full,
        };
        self.changes_impl(git, dir, cards, scope)
    }

    fn changes_impl(&self, git: &Git, dir: &Path, cards: &mut Cards, scope: Scope) -> Result<()> {
        let opening = match scope {
            Scope::Opening(current, since) => Some((current, since)),
            Scope::Full | Scope::LandingsOnly => None,
        };
        if opening.is_none() {
            cards.items.retain(|c| !c.ephemeral);
            for card in &mut cards.items {
                if card.machine.is_none() {
                    card.actual.clear();
                    card.actual_total = 0;
                    card.pending.clear();
                    card.landed.clear();
                    card.live_landings.clear();
                    card.local_delivery = card.plan.on.is_none().then(Delivery::default);
                    card.last = card.start;
                }
            }
        }
        let snapshot = self.snapshot(git, dir)?;
        let changes = &snapshot.changes;
        if opening.is_none()
            && cards.trunk.is_none()
            && changes.iter().any(|c| !c.landings.is_empty())
            && let Some(main) = snapshot.main.as_deref()
        {
            cards.trunk = Some(TrunkState::at(git, main)?);
        }
        let owners = owners::Owners::new(cards, self);
        let mut batches = HashMap::new();
        let mut auto = HashMap::new();
        let mut missing_manual = Vec::new();
        for change in changes {
            let mut latest_owned = HashMap::new();
            let path = change
                .dir
                .as_ref()
                .and_then(|dir| dir.path.as_deref())
                .unwrap_or("");
            for (position, version) in change.versions.iter().enumerate() {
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
                let index = match owners.attribute(cards, agent, path, at) {
                    Attribution::Card(i) => Some(i),
                    Attribution::Ambiguous => None,
                    Attribution::Unclaimed if matches!(scope, Scope::Full) => {
                        self.automatic(cards, &mut auto, agent, path, at, &version.base)
                    }
                    Attribution::Unclaimed => None,
                };
                let Some(index) = index else { continue };
                if let Some((current, since)) = opening
                    && current != index
                    && (!cards.items[index].active() || cards.items[index].start <= since)
                {
                    continue;
                }
                let parked_commits = cards.trunk.as_ref();
                let mut landed_commits = Vec::new();
                let mut live_commits = Vec::new();
                if opening.is_none() {
                    latest_owned.insert(index, position);
                    for landing in change
                        .landings
                        .iter()
                        .filter(|l| l.version == version.commit)
                    {
                        landed_commits.push(landing.main_commit.clone());
                        let parked = parked_commits
                            .is_some_and(|trunk| trunk.is_parked(&landing.main_commit));
                        if landing.live && !parked {
                            live_commits.push(landing.main_commit.clone());
                        }
                    }
                }
                let card = &mut cards.items[index];
                card.last = card.last.max(at);
                if opening.is_none() {
                    for commit in landed_commits {
                        if let Some(delivery) = &mut card.local_delivery {
                            delivery.add(&version.commit, &commit);
                        }
                        if !card.landed.contains(&commit) {
                            card.landed.push(commit);
                        }
                    }
                    for commit in live_commits {
                        if !card.live_landings.contains(&commit) {
                            card.live_landings.push(commit);
                        }
                    }
                }
                if !matches!(scope, Scope::LandingsOnly) {
                    batches.insert(version.commit.as_str(), (index, version.base.as_str()));
                }
            }
            for (index, position) in latest_owned {
                let card = &mut cards.items[index];
                let version = &change.versions[position];
                if change.landings.iter().any(|l| l.version == version.commit) {
                    continue;
                }
                let successors = &change.versions[position + 1..];
                let successor_landings = change
                    .landings
                    .iter()
                    .filter(|landing| successors.iter().any(|v| v.commit == landing.version));
                let mut covered = false;
                for landing in successor_landings.clone() {
                    if version
                        .in_landing(git, dir, &landing.main_commit)
                        .unwrap_or(false)
                    {
                        covered = true;
                        if let Some(delivery) = &mut card.local_delivery {
                            delivery.add(&landing.version, &landing.main_commit);
                        }
                    }
                }
                if !covered {
                    if change.state == "open" {
                        card.pending.push(change.id.clone());
                    } else if !successors.is_empty() && !change.landings.is_empty() {
                        if card.plan.to.is_none() {
                            let superseded_by = successor_landings
                                .map(|landing| landing.main_commit.as_str())
                                .collect::<Vec<_>>();
                            missing_manual.push((index, version, superseded_by));
                        } else {
                            card.local_delivery = None;
                        }
                    }
                }
            }
        }
        // 先收齐本卡各次落地，再核对丢掉的版本。补交可能另开一笔改动，
        // 必须在丢掉它的落地之后，并且实际含有原版差异。
        for (index, version, superseded_by) in missing_manual {
            let card = &mut cards.items[index];
            let recovered = !superseded_by.is_empty()
                && card.landed.iter().any(|commit| {
                    superseded_by.iter().all(|prior| {
                        *prior != commit && git.is_ancestor(prior, commit).unwrap_or(false)
                    }) && version.in_landing(git, dir, commit).unwrap_or(false)
                });
            if !recovered {
                card.local_delivery = None;
            }
        }
        if !matches!(scope, Scope::LandingsOnly) {
            diff(git, &batches, cards)?;
            for card in &mut cards.items {
                card.actual.sort();
                card.actual.dedup();
                if card.machine.is_none() {
                    card.actual_total = card.actual.len()
                }
            }
        }
        if opening.is_none() {
            for card in cards
                .items
                .iter_mut()
                .filter(|card| card.here() && card.done())
            {
                let Some(transfer) = &card.handoff else {
                    continue;
                };
                let Some(version) = transfer.version.as_deref() else {
                    continue;
                };
                let Some(delivery) = &mut card.local_delivery else {
                    continue;
                };
                if delivery
                    .covers_draft(git, dir, &transfer.base, version, &card.landed)
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(landing) = received_landing(git, dir, changes, transfer, version) {
                    delivery.add(&landing.version, &landing.main_commit);
                } else {
                    card.local_delivery = None;
                }
            }
            cards.collected = true;
        }
        Ok(())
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
        let active = |&i: &usize| {
            let t = &self.turns[i];
            t.start <= at && t.until.is_none_or(|end| at <= end)
        };
        let i = if let Some(id) = agent {
            self.by_session.get(id)?.iter().copied().rfind(active)?
        } else {
            let mut matches = self.by_dir.get(dir)?.iter().copied().filter(active);
            let first = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            first
        };
        let t = &self.turns[i];
        Some(*auto.entry(i).or_insert_with(|| {
            let session = &self.by_session[&t.identity()];
            let ordinal = session.partition_point(|&index| index < i)
                - session.partition_point(|&index| self.turns[index].start < t.start);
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
                .by_dir
                .get(&card.dir)?
                .iter()
                .map(|&i| &self.turns[i])
                .rfind(|t| t.agent == *to && t.start >= card.start)?;
            Some(turn.identity())
        })
    }

    pub fn detail(&self, card: &Card) -> Value {
        let mut value = self.summary(card);
        let turns = card.turns.iter().map(|&i| &self.turns[i]);
        value["reply"] = json!(turns.clone().rev().find_map(|t| t.reply.as_ref()));
        value["requests"] = json!(
            turns
                .map(|t| json!({"start":t.start,"text":t.text,"reply":t.reply}))
                .collect::<Vec<_>>()
        );
        value["turns_available"] = json!(self.available && card.machine.is_none());
        value
    }

    pub fn summary(&self, card: &Card) -> Value {
        let mut value = card.public();
        let reply = card
            .turns
            .iter()
            .rev()
            .find_map(|&i| self.turns[i].reply.as_ref());
        value["auto"] = json!(card.auto);
        value["last"] = json!(card.last);
        value["machine"] = json!(card.machine);
        value["actual_total"] = json!(card.actual_total);
        value["actual"] = json!(card.actual);
        value["pending"] = json!(card.pending);
        value["landed"] = json!(card.landed);
        value["live_landings"] = json!(card.live_landings);
        value["delivery"] = json!(card.complete_delivery());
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

#[derive(Deserialize, Serialize)]
struct Change {
    id: String,
    #[serde(default)]
    created: i64,
    state: String,
    dir: Option<Directory>,
    versions: Vec<Version>,
    #[serde(default)]
    landings: Vec<Landing>,
}
#[derive(Deserialize, Serialize, PartialEq)]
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

#[derive(Deserialize, Serialize)]
struct Version {
    commit: String,
    base: String,
    created: i64,
    who: Who,
}

impl Version {
    /// 后续版本可能由同目录的另一个会话记下。只有主干落地确实保留本版差异才算交付。
    fn in_landing(&self, git: &Git, dir: &Path, commit: &str) -> Result<bool> {
        crate::delivery::in_landing(git, dir, &self.base, &self.commit, commit)
    }
}
#[derive(Deserialize, Serialize)]
struct Who {
    agent: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Landing {
    version: String,
    main_commit: String,
    live: bool,
}

/// 交接确认时已核对过的草稿，可能在记结果之后才合到主干。
/// 核对同一改动里从接手版本接续的落地，以及落地中的草稿内容。
fn received_landing<'a>(
    git: &Git,
    dir: &Path,
    changes: &'a [Change],
    transfer: &Transfer,
    draft: &str,
) -> Option<&'a Landing> {
    let received = transfer.received.as_ref()?;
    let change = changes.iter().find(|change| change.id == received.change)?;
    let anchor = change
        .versions
        .iter()
        .position(|version| version.commit == received.version)?;
    change.landings.iter().rev().find(|landing| {
        change.follows_received(git, anchor, &landing.version)
            && crate::delivery::in_landing(git, dir, &transfer.base, draft, &landing.main_commit)
                .unwrap_or(false)
    })
}

impl Change {
    fn follows_received(&self, git: &Git, anchor: usize, version: &str) -> bool {
        let Some(mut at) = self.versions.iter().position(|item| item.commit == version) else {
            return false;
        };
        while at > anchor {
            let Ok(message) = git.ok(&["show", "-s", "--format=%B", &self.versions[at].commit])
            else {
                return false;
            };
            let Some(previous) = git::trailers(&message, "Aigit-Previous").pop() else {
                return false;
            };
            let Some(offset) = self.versions[anchor..at]
                .iter()
                .position(|item| item.commit == previous)
            else {
                return false;
            };
            at = anchor + offset;
        }
        at == anchor
    }
}

fn diff(git: &Git, batches: &HashMap<&str, (usize, &str)>, cards: &mut Cards) -> Result<()> {
    if batches.is_empty() {
        return Ok(());
    }
    #[derive(Serialize, Deserialize)]
    struct Files {
        base: String,
        paths: Vec<String>,
    }
    let mut cache: HashMap<String, Files> = changes::cached(git, "files").unwrap_or_default();
    // 版本和基线都相同，两个 Git 对象的文件差异就相同。
    let mut input = String::new();
    let mut missing = HashMap::new();
    for (&commit, &(index, base)) in batches {
        if let Some(files) = cache.get(commit).filter(|f| f.base == base) {
            cards.items[index]
                .actual
                .extend(files.paths.iter().cloned());
        } else {
            input.push_str(&format!("{commit} {base}\n"));
            missing.insert(
                commit,
                Files {
                    base: base.to_owned(),
                    paths: Vec::new(),
                },
            );
        }
    }
    if missing.is_empty() {
        return Ok(());
    }
    // diff-tree --stdin 把每个版本的提交号放在它的文件列表前。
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
        if let Some((&key, _)) = missing.get_key_value(name.as_ref()) {
            current = Some(key);
        } else {
            let key = current.ok_or_else(|| Error::new("git", "版本差异缺少提交号"))?;
            missing.get_mut(key).unwrap().paths.push(name.into_owned());
        }
    }
    for (commit, files) in missing {
        let index = batches[commit].0;
        cards.items[index]
            .actual
            .extend(files.paths.iter().cloned());
        cache.insert(commit.to_owned(), files);
    }
    changes::save(git, "files", &cache);
    Ok(())
}
