use aigit_plugin_kit::{Error, Result, err, fsutil, now};
use clap::Args;
use serde::{Deserialize, Serialize};
use std::{fs, path::Path};

#[derive(Args, Serialize, Deserialize, Default)]
pub struct Plan {
    #[arg(long)]
    pub goal: Option<String>,
    #[arg(long)]
    pub done_when: Option<String>,
    #[arg(long)]
    pub plan: Option<String>,
    #[arg(long = "file")]
    pub files: Vec<String>,
    #[arg(long = "alters")]
    pub alters: Vec<String>,
    #[arg(long = "test")]
    pub tests: Vec<String>,
    #[arg(long)]
    pub minutes: Option<u32>,
    #[arg(long = "after")]
    pub after: Vec<String>,
    #[arg(long)]
    pub follows: Option<String>,
}

impl Plan {
    pub fn update(&mut self, patch: Self) {
        self.goal = patch.goal.or(self.goal.take());
        self.done_when = patch.done_when.or(self.done_when.take());
        self.plan = patch.plan.or(self.plan.take());
        self.minutes = patch.minutes.or(self.minutes);
        self.follows = patch.follows.or(self.follows.take());
        if !patch.files.is_empty() {
            self.files = patch.files
        }
        if !patch.alters.is_empty() {
            self.alters = patch.alters
        }
        if !patch.tests.is_empty() {
            self.tests = patch.tests
        }
        if !patch.after.is_empty() {
            self.after = patch.after
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct Card {
    pub format: u32,
    pub id: String,
    #[serde(flatten)]
    pub plan: Plan,
    pub agent: Option<String>,
    pub dir: String,
    pub main: String,
    pub start: i64,
    pub end: Option<i64>,
    pub state: String,
    pub result: Option<String>,
    pub lessons: Vec<String>,
    #[serde(skip)]
    pub auto: bool,
    #[serde(skip)]
    pub actual: Vec<String>,
    #[serde(skip)]
    pub pending: Vec<String>,
    #[serde(skip)]
    pub landed: Vec<String>,
    #[serde(skip)]
    pub turns: Vec<usize>,
    #[serde(skip)]
    pub machine: Option<String>,
    #[serde(skip)]
    pub last: i64,
    #[serde(skip)]
    pub actual_total: usize,
    #[serde(skip)]
    pub from_reply: bool,
}

impl Card {
    pub fn new(
        id: String,
        plan: Plan,
        agent: Option<String>,
        dir: String,
        main: String,
        start: i64,
    ) -> Self {
        Self {
            format: 1,
            id,
            plan,
            agent,
            dir,
            main,
            start,
            end: None,
            state: "open".into(),
            result: None,
            lessons: vec![],
            auto: false,
            actual: vec![],
            pending: vec![],
            landed: vec![],
            turns: vec![],
            machine: None,
            last: start,
            actual_total: 0,
            from_reply: false,
        }
    }
    pub fn fresh(&self) -> bool {
        self.open() && self.last >= now() - 86400
    }
    pub fn location(&self) -> String {
        self.machine.as_ref().map_or_else(String::new, |id| {
            format!(" 在 {} 上", aigit_plugin_kit::short_id(id))
        })
    }
    pub fn open(&self) -> bool {
        self.state == "open"
    }
    pub fn owns(&self, agent: Option<&str>, dir: &str) -> bool {
        if self.machine.is_some() {
            return false;
        }
        match self.agent.as_deref() {
            Some(id) => Some(id) == agent,
            None => self.dir == dir,
        }
    }
    pub fn finish(&mut self, state: &str, result: Option<String>, lessons: Vec<String>) {
        self.end = Some(now());
        self.state = state.into();
        self.result = result;
        self.lessons = lessons;
    }
    pub fn save(&self, root: &Path) -> Result<()> {
        fsutil::write_atomic(
            &root.join(format!("{}.json", self.id)),
            &serde_json::to_vec(self)?,
            false,
            false,
        )?;
        Ok(())
    }
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.plan
            .files
            .iter()
            .chain(&self.actual)
            .map(String::as_str)
    }
}

fn read(path: &Path) -> Result<Card> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if value["format"] != 1 {
        return err("format", "不支持的任务卡格式");
    }
    let mut card: Card = serde_json::from_value(value)?;
    card.last = card.start;
    if path.file_stem().and_then(|s| s.to_str()) != Some(&card.id) || card.plan.goal.is_none() {
        return err("format", "任务卡号或目标有误");
    }
    Ok(card)
}

#[derive(Default)]
pub struct Cards {
    pub items: Vec<Card>,
    pub errors: Vec<String>,
}

impl Cards {
    pub fn load(root: &Path) -> Result<Self> {
        let mut cards = Self::default();
        if !root.exists() {
            return Ok(cards);
        }
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.extension().is_none_or(|s| s != "json") {
                continue;
            }
            match read(&path) {
                Ok(card) => cards.items.push(card),
                Err(e) => {
                    let report = format!("{}：{}", path.display(), e);
                    eprintln!("{report}");
                    cards.errors.push(report);
                }
            }
        }
        cards
            .items
            .sort_by(|a, b| b.start.cmp(&a.start).then_with(|| a.id.cmp(&b.id)));
        Ok(cards)
    }
    pub fn find(&self, id: &str) -> Result<usize> {
        let mut matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, c)| c.id.starts_with(id));
        let Some((index, first)) = matches.next() else {
            return err("not_found", format!("找不到任务卡 {id}"));
        };
        let candidates = std::iter::once(first)
            .chain(matches.map(|(_, c)| c))
            .map(|c| c.id.as_str())
            .collect::<Vec<_>>();
        if candidates.len() > 1 {
            return err(
                "ambiguous",
                format!("卡号不唯一：{}", candidates.join("、")),
            );
        }
        Ok(index)
    }
    pub fn current(&self, agent: Option<&str>, dir: &str) -> Option<usize> {
        self.items
            .iter()
            .position(|c| c.open() && !c.auto && c.owns(agent, dir))
    }
    pub fn id(&self) -> Result<String> {
        loop {
            let id = format!(
                "{:08x}",
                getrandom::u32().map_err(|e| Error::new("random", e.to_string()))?
            );
            if !self.items.iter().any(|c| c.id == id) {
                return Ok(id);
            }
        }
    }
}
