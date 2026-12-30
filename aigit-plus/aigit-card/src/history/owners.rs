use super::{Attribution, Card, Cards, History};
use aigit_plugin_kit::{Result, git::Git};
use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

/// Index only stored local cards. Automatic cards created while walking versions
/// must never compete with the stored cards for subsequent versions.
pub(super) struct Owners {
    by_session: HashMap<String, Vec<usize>>,
    by_dir: HashMap<String, Vec<usize>>,
    closes: Vec<Option<i64>>,
    same_turn: Vec<Option<i64>>,
}

impl Owners {
    pub fn new(cards: &Cards, history: &History) -> Self {
        let mut owners = Self {
            by_session: HashMap::new(),
            by_dir: HashMap::new(),
            closes: Vec::with_capacity(cards.items.len()),
            same_turn: Vec::with_capacity(cards.items.len()),
        };
        for (index, card) in cards.items.iter().enumerate() {
            owners.closes.push(card.end);
            owners.same_turn.push(None);
            if card.ephemeral || card.machine.is_some() || card.plan.on.is_some() {
                continue;
            }
            if !card.dir.is_empty() {
                owners
                    .by_dir
                    .entry(card.dir.clone())
                    .or_default()
                    .push(index);
            }
            if let Some(agent) = &card.agent {
                owners
                    .by_session
                    .entry(agent.clone())
                    .or_default()
                    .push(index);
            }
            // 写结果后仍可能在同一轮落地。对每张卡只定位一次上一轮和下一轮。
            if let Some(end) = card.end
                && let Some(session) = history.worker(card)
                && let Some(turns) = history.by_session.get(&session)
            {
                let pos = turns.partition_point(|&i| history.turns[i].start <= end);
                if pos > 0 {
                    let next = turns.get(pos).map(|&i| history.turns[i].start - 1);
                    owners.closes[index] = next;
                    if card.done() {
                        let until = history.turns[turns[pos - 1]].until.unwrap_or(i64::MAX);
                        owners.same_turn[index] = Some(until.min(next.unwrap_or(i64::MAX)));
                    }
                }
            }
        }
        owners
    }

    /// 有会话时先按会话认领，找不到才看没有标会话的同目录卡。
    pub fn attribute(&self, cards: &Cards, agent: Option<&str>, dir: &str, at: i64) -> Attribution {
        let matches =
            |&i: &usize| cards.items[i].start <= at && self.closes[i].is_none_or(|end| at <= end);
        let in_dir = self.by_dir.get(dir).into_iter().flatten().copied();
        if let Some(id) = agent {
            let newest = self
                .by_session
                .get(id)
                .into_iter()
                .flatten()
                .copied()
                .filter(matches)
                .max_by_key(|&i| {
                    let c = &cards.items[i];
                    (
                        c.start,
                        c.end.is_none(),
                        !c.awaiting_landing(),
                        c.end.unwrap_or(i64::MAX),
                    )
                });
            if let Some(index) = newest {
                return Attribution::Card(index);
            }
            return unique(
                in_dir
                    .filter(|&i| cards.items[i].agent.is_none())
                    .filter(matches),
            );
        }
        // 没有会话标识，只有同目录唯一开着的卡可以认领。同秒换卡时优先仍开着的一张，
        // 写过结果只等落地的让位给还在做的。
        let open = in_dir.clone().filter(|&i| {
            let card = &cards.items[i];
            card.start <= at && card.end.is_none_or(|end| at <= end)
        });
        match unique(open.clone()) {
            Attribution::Card(i) => Attribution::Card(i),
            Attribution::Ambiguous => {
                match unique(open.filter(|&i| {
                    let card = &cards.items[i];
                    card.end != Some(at) && !card.awaiting_landing()
                })) {
                    Attribution::Card(i) => Attribution::Card(i),
                    _ => Attribution::Ambiguous,
                }
            }
            Attribution::Unclaimed => unique(in_dir.filter(|&i| {
                let card: &Card = &cards.items[i];
                card.start <= at
                    && card.end.is_some_and(|end| end < at)
                    && self.same_turn[i].is_some_and(|end| at <= end)
            })),
        }
    }
}

fn unique(mut candidates: impl Iterator<Item = usize>) -> Attribution {
    match (candidates.next(), candidates.next()) {
        (Some(index), None) => Attribution::Card(index),
        (None, _) => Attribution::Unclaimed,
        _ => Attribution::Ambiguous,
    }
}

impl History {
    /// 说明一批提交的来源只要认领它们的版本，省去核对交付、待办和其他落地。
    pub fn origins(
        &self,
        git: &Git,
        dir: &Path,
        cards: &mut Cards,
        commits: &[String],
    ) -> Result<()> {
        let wanted: HashSet<_> = commits.iter().map(String::as_str).collect();
        let owners = Owners::new(cards, self);
        let snapshot = self.snapshot(git, dir)?;
        for change in &snapshot.changes {
            let path = change
                .dir
                .as_ref()
                .and_then(|d| d.path.as_deref())
                .unwrap_or("");
            for landing in change
                .landings
                .iter()
                .filter(|l| wanted.contains(l.main_commit.as_str()))
            {
                if let Some(version) = change.versions.iter().find(|v| v.commit == landing.version)
                    && let Attribution::Card(index) =
                        owners.attribute(cards, version.who.agent.as_deref(), path, version.created)
                {
                    cards.items[index].landed.push(landing.main_commit.clone());
                }
            }
        }
        Ok(())
    }
}
