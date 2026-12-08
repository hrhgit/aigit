//! Automatic blocks, step one: only check. After a block ran on main, the
//! files it depends on by its read set (`readset.rs`) and by the dependency
//! graph (`aigit-graph`, from the block's own files down, on main before and
//! after) are compared with what `aigit-test.block.<name>.paths` and
//! `aigit-test.global` cover. What they miss is kept and shown as an
//! `uncovered` alarm, for someone to add to the configuration.

use crate::bisect::EvalCtx;
use crate::config::{BlockConfig, Config};
use crate::git::Repo;
use crate::state::StateDb;
use crate::{Result, glob};
use aigit_graph::Graph;
use rusqlite::params;
use std::collections::{BTreeMap, BTreeSet};

/// A file a block depends on but its configuration does not cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Uncovered {
    pub path: String,
    /// `read` (in the read set), `graph` (reached on the dependency graph)
    /// or `read+graph`.
    pub source: String,
    pub since: i64,
}

/// The dependency graphs of main before (the main tested last) and after
/// (the main being tested), built once for every block checked.
pub struct Graphs<'a> {
    repo: &'a Repo,
    before: Option<String>,
    after: String,
    built: Option<Vec<Graph>>,
}

impl<'a> Graphs<'a> {
    pub fn new(repo: &'a Repo, before: Option<&str>, after: &str) -> Self {
        let before = before.filter(|b| *b != after).map(str::to_string);
        Self {
            repo,
            before,
            after: after.to_string(),
            built: None,
        }
    }

    fn graphs(&mut self) -> Result<&[Graph]> {
        if self.built.is_none() {
            let repo = aigit_graph::Repo::from_git((**self.repo).clone());
            let after = Graph::build(&repo, &self.after)?;
            let mut built = vec![];
            if let Some(before) = &self.before {
                // Main may have been rewritten under it: then only after.
                if let Ok(g) = after.update(&repo, before) {
                    built.push(g);
                }
            }
            built.push(after);
            self.built = Some(built);
        }
        Ok(self.built.as_deref().unwrap_or_default())
    }

    /// Files reached from `seeds` in the package of each, on either graph.
    fn reached(&mut self, seeds: &[String]) -> Result<BTreeSet<String>> {
        let seeds: Vec<&str> = seeds.iter().map(String::as_str).collect();
        let mut out = BTreeSet::new();
        for g in self.graphs()? {
            out.extend(g.transitive_dependencies_in_package(&seeds));
        }
        Ok(out)
    }
}

/// Check the configured blocks that ran (`ran`, by name) against their
/// read sets and the dependency graph (`coverage.rs`). Skipped when Step 2
/// (`autoBlocks`) is on because dependencies are tracked automatically.
pub fn check_ran(
    ctx: &mut EvalCtx<'_>,
    ran: &[&str],
    before: Option<&str>,
    main: &str,
) -> Result<()> {
    let config = ctx.config;
    if config.auto_blocks {
        return Ok(());
    }
    let blocks: Vec<BlockConfig> = ran
        .iter()
        .filter_map(|name| config.blocks.get(*name))
        .filter(|b| !b.paths.is_empty())
        .cloned()
        .collect();
    if blocks.is_empty() {
        return Ok(());
    }
    let tree = ctx.tree_paths(main)?;
    let commits: Vec<&str> = match before {
        Some(b) if b != main => vec![b, main],
        _ => vec![main],
    };
    for block in &blocks {
        let graph_reached = if config.graph_check {
            let seeds: Vec<String> = tree
                .iter()
                .filter(|p| glob::matches_any(&block.paths, p))
                .cloned()
                .collect();
            let mut reached = BTreeSet::new();
            for &commit in &commits {
                if let Ok(paths) = ctx.reached_in_package(commit, &seeds) {
                    reached.extend(paths);
                } else if commit == main {
                    reached.extend(ctx.reached_in_package(commit, &seeds)?);
                }
            }
            Some(reached)
        } else {
            None
        };
        check_with_reached(ctx.db, config, block, &tree, graph_reached.as_ref())?;
    }
    Ok(())
}

/// Whether `path` is covered for `block`: by its paths or the globals.
fn covered(config: &Config, block: &BlockConfig, path: &str) -> bool {
    glob::matches_any(&block.paths, path) || glob::matches_any(&config.globals, path)
}

/// Check `block` after it ran on main: `tree` is main's files. Keeps what
/// is not covered (a file already kept keeps its `since`).
pub fn check(
    db: &StateDb,
    config: &Config,
    block: &BlockConfig,
    tree: &[String],
    graphs: Option<&mut Graphs<'_>>,
) -> Result<()> {
    let graph_reached = match graphs {
        Some(graphs) if !block.paths.is_empty() => {
            let seeds: Vec<String> = tree
                .iter()
                .filter(|p| glob::matches_any(&block.paths, p))
                .cloned()
                .collect();
            Some(graphs.reached(&seeds)?)
        }
        _ => None,
    };
    check_with_reached(db, config, block, tree, graph_reached.as_ref())
}

fn check_with_reached(
    db: &StateDb,
    config: &Config,
    block: &BlockConfig,
    tree: &[String],
    graph_reached: Option<&BTreeSet<String>>,
) -> Result<()> {
    if block.paths.is_empty() {
        return Ok(()); // a block without paths depends on everything
    }
    let key = crate::config::block_key(&block.name);
    let in_tree: BTreeSet<&str> = tree.iter().map(String::as_str).collect();
    let mut found: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    for path in db.reads(&key)?.seen {
        found.entry(path).or_default().insert("read");
    }
    if let Some(reached) = graph_reached {
        for path in reached {
            found.entry(path.clone()).or_default().insert("graph");
        }
    }
    let now: BTreeMap<String, String> = found
        .into_iter()
        .filter(|(p, _)| in_tree.contains(p.as_str()) && !covered(config, block, p))
        .map(|(p, from)| (p, from.into_iter().collect::<Vec<_>>().join("+")))
        .collect();
    let was: BTreeMap<String, i64> = db
        .uncovered(&key)?
        .into_iter()
        .map(|u| (u.path, u.since))
        .collect();
    let tx = db.conn().unchecked_transaction()?;
    tx.execute("DELETE FROM uncovered WHERE block_key=?1", [&key])?;
    {
        let mut put = tx.prepare(
            "INSERT INTO uncovered(block_key, path, source, since) VALUES(?1, ?2, ?3, ?4)",
        )?;
        let t = crate::now();
        for (path, source) in &now {
            let since = was.get(path).copied().unwrap_or(t);
            put.execute(params![key, path, source, since])?;
        }
    }
    tx.commit()?;
    Ok(())
}

impl StateDb {
    /// What is kept as not covered for `block_key`, by path.
    pub fn uncovered(&self, block_key: &str) -> Result<Vec<Uncovered>> {
        let mut stmt = self.conn().prepare(
            "SELECT path, source, since FROM uncovered WHERE block_key=?1 ORDER BY path",
        )?;
        let rows = stmt.query_map([block_key], |r| {
            Ok(Uncovered {
                path: r.get(0)?,
                source: r.get(1)?,
                since: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

/// What `status` shows for `block`: what is kept, less what the
/// configuration covers by now (added since it was found).
pub fn alarm_files(db: &StateDb, config: &Config, block: &BlockConfig) -> Result<Vec<Uncovered>> {
    let key = crate::config::block_key(&block.name);
    let kept = db.uncovered(&key)?;
    Ok(kept
        .into_iter()
        .filter(|u| !covered(config, block, &u.path))
        .collect())
}

/// The alarm's text: `块 <name> 读了或引用到 N 个不在配置里的文件：…`.
pub fn alarm_text(block: &str, files: &[Uncovered]) -> String {
    const LIMIT: usize = 5;
    let shown: Vec<String> = files
        .iter()
        .take(LIMIT)
        .map(|u| format!("{}（{}）", u.path, source_word(&u.source)))
        .collect();
    let more = if files.len() > LIMIT {
        format!(" 等 {} 个", files.len())
    } else {
        String::new()
    };
    format!(
        "块 {block} 读了或依赖图上引用到 {} 个不在 aigit-test.block.{block}.paths 里的文件：{}{more}。是这块依赖的就补进配置",
        files.len(),
        shown.join("、")
    )
}

fn source_word(source: &str) -> &'static str {
    match source {
        "read" => "读了",
        "graph" => "图上引用到",
        _ => "读了，图上也引用到",
    }
}
