//! 从裸仓库的引用整理工作记录。跨请求只在内存里留读过的对象和上一次结果。
mod history;
mod server;
mod sheets;

use aigit_multi_kit::{Repo, notify::RefWatch, refs};
use aigit_plugin_kit::{Result, err, now};
use aigit_web_kit::work::{self, Input};
use history::History;
use serde_json::{Value, json};
use sheets::Sheets;
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};

const ROOTS: &[&str] = &["refs/heads/", "refs/aigit/machines/", "refs/aigit/v/"];

pub struct Site {
    repo: Repo,
    watch: RefWatch,
    refs: BTreeMap<String, String>,
    sheets: Sheets,
    history: History,
    distance: HashMap<(String, String), Value>,
    view: Option<Arc<Value>>,
    rev: u64,
}

impl Site {
    pub fn open(path: &Path) -> Result<Self> {
        let repo = Repo::discover(path, false)?;
        if path.canonicalize()? != repo.common_dir.canonicalize()?
            || repo.ok(&["rev-parse", "--is-bare-repository"])? != "true"
        {
            return err("repository", "请指定裸 Git 仓库的目录");
        }
        Ok(Self {
            repo,
            watch: RefWatch::default(),
            refs: BTreeMap::new(),
            sheets: Sheets::default(),
            history: History::default(),
            distance: HashMap::new(),
            view: None,
            rev: 0,
        })
    }

    /// 只有页面连接或有人取总表时才调用。文件戳变了才问 Git，引用值变了才整理。
    pub fn work(&mut self) -> Result<Arc<Value>> {
        if self.view.is_none() {
            self.watch = RefWatch::new(&self.repo.common_dir, ROOTS);
        }
        if self.view.is_none() || self.watch.changed() {
            let current = self.repo.list_refs_many(ROOTS)?;
            self.watch
                .add_parents(&self.repo.common_dir, current.keys().cloned());
            if current != self.refs || self.view.is_none() {
                self.refs = current;
                self.view = Some(Arc::new(self.build()?));
                self.rev += 1;
            }
        }
        Ok(self.view.as_ref().unwrap().clone())
    }

    fn build(&mut self) -> Result<Value> {
        let now = now();
        let since = now - 14 * 86400;
        let mut machines = self.sheets.read(&self.repo, &self.refs)?;
        let branch = machines
            .active
            .first()
            .map_or("main", |m| m.branch.as_str());
        let shared = self
            .refs
            .get(&refs::remote_main_ref(branch))
            .map(String::as_str);
        let changes = self
            .history
            .read(&self.repo, shared, since, &mut machines)?;
        work::measure(&self.repo, &machines.rows, shared, &mut self.distance);
        Ok(work::build(&Input {
            now,
            since,
            repo: &json!(self.repo.common_dir.to_string_lossy()),
            decisions: &json!([]),
            errors: machines.errors,
            local_machine: None,
            turns: None,
            cards: &machines.cards,
            titles: Value::Null,
            reported: Some(&Value::Array(machines.reported)),
            machines: &machines.rows,
            machine_names: BTreeMap::new(),
            shared,
            changes: &changes,
            commits: &self.history.commits,
            unshared: Some(vec![]),
            distance: &self.distance,
        }))
    }
}
