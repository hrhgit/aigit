//! 按第一父提交保存历史窗口。测试说明固定在同一份 Git 对象上，
//! 合并带来的侧边提交和该步一起进出窗口，不能按扁平列表截断。

use super::{MainCommit, Repo, first_change};
use crate::Result;
use aigit_plugin_kit::{fsutil, git, notes, snapshot};
use serde::{Deserialize, Serialize};
use std::fs;

const FORMAT: u32 = 1;

type Step = (MainCommit, Vec<String>);

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct Basis {
    format: u32,
    limit: usize,
    notes: Option<String>,
    config: Vec<(String, Option<String>)>,
}

#[derive(Serialize, Deserialize)]
struct History {
    basis: Basis,
    groups: Vec<Vec<MainCommit>>,
}

impl Repo {
    // 浅仓库或改写了父链时，相同的提交号不能保证能读到同一段历史。
    pub(super) fn stable_history(&self) -> bool {
        !std::env::var_os(snapshot::DISABLE_ENV).is_some_and(|v| !v.is_empty())
            && !self.common_dir.join("shallow").exists()
            && !self.common_dir.join("info/grafts").exists()
            && std::env::var_os("GIT_SHALLOW_FILE").is_none()
            && std::env::var_os("GIT_GRAFT_FILE").is_none()
    }

    /// 主干最近 limit 步，每一步的合并记录排在它带进来的侧边提交之前。
    pub fn main_log(&self, limit: usize) -> Result<Vec<MainCommit>> {
        if limit == 0 {
            return Ok(vec![]);
        }
        let Some(head) = self.main_commit()? else {
            return Ok(vec![]);
        };
        let log = Log {
            repo: self,
            notes: git::resolve_ref_fast(&self.common_dir, &self.common_dir, notes::NOTES_REF),
            limit,
        };
        let groups = if self.state_dir.is_dir() && self.stable_history() {
            log.window(&head)?
        } else {
            log.expand(log.first_parent(&head)?)?
        };
        Ok(groups.into_iter().flatten().collect())
    }
}

struct Log<'a> {
    repo: &'a Repo,
    notes: Option<String>,
    limit: usize,
}

impl Log<'_> {
    fn window(&self, head: &str) -> Result<Vec<Vec<MainCommit>>> {
        let path = self.repo.state_dir.join("history.json");
        let basis = Basis {
            format: FORMAT,
            limit: self.limit,
            notes: self.notes.clone(),
            config: self
                .repo
                .config_regexp_opt(r"^(trailer|i18n|log|notes)\.")?,
        };
        let mut groups = None;
        if let Ok(bytes) = fs::read(&path)
            && let Ok(old) = serde_json::from_slice::<History>(&bytes)
            && old.basis == basis
            && let Some(tip) = old.groups.first().and_then(|group| group.first())
        {
            if tip.commit == head {
                return Ok(old.groups);
            }
            // 范围查询会排除旧端点的所有祖先。主干换线时可能在别的祖先处
            // 停下，甚至一个提交都不返回，必须看到第一父链直接接到旧端点。
            if let Ok(steps) = self.first_parent(&format!("{}..{head}", tip.commit))
                && (steps.len() == self.limit
                    || steps.last().and_then(|(_, parents)| parents.first()) == Some(&tip.commit))
            {
                let mut new = self.expand(steps)?;
                new.extend(old.groups.into_iter().take(self.limit - new.len()));
                groups = Some(new);
            }
        }
        let groups = match groups {
            Some(groups) => groups,
            None => self.expand(self.first_parent(head)?)?,
        };
        let history = History { basis, groups };
        if let Ok(bytes) = serde_json::to_vec(&history) {
            let _ = fsutil::write_atomic(&path, &bytes, false, false);
        }
        Ok(history.groups)
    }

    fn first_parent(&self, range: &str) -> Result<Vec<Step>> {
        self.read(
            &["--first-parent", &format!("-n{}", self.limit), range, "--"],
            None,
        )
    }

    fn read(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<Step>> {
        let mut cmd = self.repo.command();
        cmd.arg("log");
        // --notes=<名字> 会自动补 refs/notes/。用默认说明的环境变量才能直接指定
        // 对象号，防止分几次读取时混入中途追加的测试结果。没有说明时去掉 %N。
        if let Some(notes) = &self.notes {
            cmd.env("GIT_NOTES_REF", notes)
                .env("GIT_NOTES_DISPLAY_REF", "")
                .args(["--notes", MAIN_LOG_FORMAT]);
        } else {
            cmd.arg("--no-notes").arg(MAIN_LOG_FORMAT.replace("%N", ""));
        }
        let out = git::output(cmd.args(args), input)?.checked(|| "读取主干历史".to_owned())?;
        Ok(parse_main_commits(&out.text()))
    }

    fn expand(&self, steps: Vec<Step>) -> Result<Vec<Vec<MainCommit>>> {
        let mut sides = self.side_history(&steps, self.limit.max(256))?;
        let mut groups = Vec::with_capacity(steps.len());
        for (commit, _) in steps {
            let side = sides.remove(&commit.commit);
            let mut group = vec![commit];
            if let Some(side) = side {
                group.extend(side);
            }
            groups.push(group);
        }
        Ok(groups)
    }

    // 最早一次合并的第一父提交之前的历史，不属于任何一步的新增提交。
    // 从旧向新认领侧边历史，已经出现过的提交在下一步就不再计入。
    fn side_history(
        &self,
        steps: &[Step],
        limit: usize,
    ) -> Result<std::collections::HashMap<String, Vec<MainCommit>>> {
        use std::collections::HashMap;
        let mut groups = HashMap::new();
        let merges: Vec<_> = steps.iter().rev().filter(|(_, p)| p.len() > 1).collect();
        let Some((_, oldest)) = merges.first() else {
            return Ok(groups);
        };
        if let [(step, parents)] = merges.as_slice() {
            let side = self.side_log(&parents[1..], &parents[0], Some(limit))?;
            groups.insert(
                step.commit.clone(),
                side.into_iter().map(|(c, _)| c).collect(),
            );
            return Ok(groups);
        }
        let mut tips = Vec::new();
        for (_, parents) in &merges {
            tips.extend_from_slice(&parents[1..]);
        }
        let mut remaining: HashMap<_, _> = self
            .side_log(&tips, &oldest[0], None)?
            .into_iter()
            .map(|(c, p)| (c.commit.clone(), (c, p)))
            .collect();
        for (step, parents) in steps.iter().rev() {
            remaining.remove(&step.commit);
            if parents.len() < 2 {
                continue;
            }
            let mut side = Vec::new();
            let mut pending = parents[1..].to_vec();
            let mut branches = false;
            while let Some(id) = pending.pop() {
                let Some((commit, previous)) = remaining.remove(&id) else {
                    continue;
                };
                // 有多条可选父链时，仍让 Git 按这一步原有的起点排序。
                branches |= pending.iter().any(|p| remaining.contains_key(p));
                pending.extend(previous);
                if side.len() < limit {
                    side.push(commit);
                }
            }
            if branches {
                side = self
                    .side_log(&parents[1..], &parents[0], Some(limit))?
                    .into_iter()
                    .map(|(c, _)| c)
                    .collect();
            }
            groups.insert(step.commit.clone(), side);
        }
        Ok(groups)
    }

    fn side_log(&self, tips: &[String], exclude: &str, limit: Option<usize>) -> Result<Vec<Step>> {
        let mut args = vec!["--topo-order"];
        let count;
        if let Some(n) = limit {
            count = format!("-n{n}");
            args.push(&count);
        }
        args.push("--stdin");
        let revisions = format!("{}\n^{exclude}\n", tips.join("\n"));
        self.read(&args, Some(revisions.as_bytes()))
    }
}

const MAIN_LOG_FORMAT: &str =
    "--format=%H%x1f%P%x1f%ct%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x2c)%x1f%N%x1e";

fn parse_main_commits(text: &str) -> Vec<Step> {
    aigit_plugin_kit::git::split_log_records(text)
        .filter_map(|rec| {
            let mut f = rec.splitn(5, '\x1f');
            let commit = f.next()?.trim().to_string();
            if commit.is_empty() {
                return None;
            }
            let parents = f
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_string)
                .collect();
            Some((
                MainCommit {
                    commit,
                    time: f.next()?.trim().parse().unwrap_or(0),
                    change: first_change(f.next().unwrap_or("")),
                    note: f.next().unwrap_or("").trim().to_string(),
                },
                parents,
            ))
        })
        .collect()
}
