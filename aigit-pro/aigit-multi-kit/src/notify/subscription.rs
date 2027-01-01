//! 引用旧值只看上一批。已确认的对象属于这条连接，删掉引用也不必重传。
//! 对方收完一批才发下一批，等待期间的变化合进下一批。收得慢时只会跳过中间状态，不会越排越长。
use super::{Event, RefWatch, Signal, idle};
use crate::{Repo, Result, err, refs};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, Write};
use std::sync::mpsc;

pub const PROTOCOL: u8 = 3;
pub type Tips = BTreeMap<String, String>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Selection {
    pub branch: String,
    pub candidate: Option<String>,
    pub machines: bool,
    // 事实分块和版本目录都是单子的父提交，跟单子一起打包。
    pub facts: bool,
    pub drafts: bool,
}

impl Selection {
    pub fn includes(&self, name: &str) -> bool {
        if let Some(branch) = refs::parse_head_ref(name) {
            return self.branch == branch || self.candidate.as_deref() == Some(branch);
        }
        ((self.machines || self.facts) && refs::parse_machine_ref(name).is_some())
            || (self.drafts && refs::parse_version_ref(name).is_some())
    }

    fn roots(&self) -> Vec<&'static str> {
        let mut roots = vec!["refs/heads/"];
        if self.machines || self.facts {
            roots.push("refs/aigit/machines/");
        }
        if self.drafts {
            roots.push("refs/aigit/v/");
        }
        roots
    }
}

#[derive(Serialize, Deserialize)]
pub struct Subscribe {
    pub protocol: u8,
    pub want: Selection,
    pub have: Tips,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Change {
    pub old: Option<String>,
    pub new: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Batch {
    pub protocol: u8,
    pub changes: BTreeMap<String, Change>,
    pub pack_bytes: usize,
}

/// 告诉服务器这一批已经收下。
pub fn received(input: &mut impl Write) -> Result<()> {
    let mut line = serde_json::to_vec(&Signal {
        protocol: PROTOCOL,
        event: Event::Received,
    })?;
    line.push(b'\n');
    input.write_all(&line)?;
    input.flush()?;
    Ok(())
}

fn changes(before: &Tips, after: &Tips) -> BTreeMap<String, Change> {
    let mut result = BTreeMap::new();
    for (name, oid) in after {
        let old = before.get(name);
        if old != Some(oid) {
            result.insert(
                name.clone(),
                Change {
                    old: old.cloned(),
                    new: Some(oid.clone()),
                },
            );
        }
    }
    for (name, oid) in before {
        if !after.contains_key(name) {
            result.insert(
                name.clone(),
                Change {
                    old: Some(oid.clone()),
                    new: None,
                },
            );
        }
    }
    result
}

fn pack(
    repo: &Repo,
    known: &BTreeSet<String>,
    changes: &BTreeMap<String, Change>,
) -> Result<Vec<u8>> {
    let mut revisions = String::new();
    for oid in changes
        .values()
        .filter_map(|c| c.new.as_ref())
        .collect::<BTreeSet<_>>()
    {
        if !known.contains(oid) {
            revisions.push_str(oid);
            revisions.push('\n');
        }
    }
    if revisions.is_empty() {
        return Ok(Vec::new());
    }
    // 断线期间旧单子可能已经被清扫。只减去服务器还能读到的提交。
    let known: Vec<_> = known.iter().cloned().collect();
    let missing: BTreeSet<_> = repo.missing_commits(&known)?.into_iter().collect();
    for oid in known {
        if !missing.contains(&oid) {
            revisions.push('^');
            revisions.push_str(&oid);
            revisions.push('\n');
        }
    }
    Ok(repo
        .run_input(
            &[
                "pack-objects",
                "--stdout",
                "--revs",
                "--thin",
                "--delta-base-offset",
            ],
            Some(revisions.as_bytes()),
        )?
        .checked(|| "生成订阅增量包".into())?
        .stdout)
}

pub(super) fn serve(repo: &Repo, once: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    serde_json::to_writer(
        &mut out,
        &Signal {
            protocol: PROTOCOL,
            event: Event::Ready,
        },
    )?;
    out.write_all(b"\n")?;
    out.flush()?;
    let mut line = String::new();
    if io::stdin().read_line(&mut line)? == 0 {
        return Ok(());
    }
    let Subscribe {
        protocol,
        want,
        have: mut previous,
    } = serde_json::from_str(&line)?;
    if protocol != PROTOCOL {
        return err(
            "notify_protocol",
            format!("订阅协议 {protocol} 不受支持，需要 {PROTOCOL}"),
        );
    }
    for (name, oid) in &previous {
        if !want.includes(name) || gix::ObjectId::from_hex(oid.as_bytes()).is_err() {
            return err("notify", "订阅基线无效");
        }
    }
    // 一行是一次收妥。读到头表示对方断开，发送端随线程结束释放。
    let (sender, received) = mpsc::channel();
    let (closed, until_eof) = io::pipe()?;
    std::thread::spawn(move || {
        let _until_eof = until_eof;
        for line in io::stdin().lock().lines() {
            if line.is_err() || sender.send(()).is_err() {
                return;
            }
        }
    });
    let roots = want.roots();
    let mut watch = RefWatch::new(&repo.common_dir, &roots);
    // 缺失多级目录时，中间一层在登记期间出现也要重新选取监听位置。
    watch.add_parents(
        &repo.common_dir,
        roots
            .iter()
            .map(|s| s.trim_end_matches('/').to_owned())
            .chain(std::iter::once("reftable/tables.list".to_owned())),
    );
    let heads = std::iter::once(&want.branch).chain(&want.candidate);
    watch.add_parents(&repo.common_dir, heads.map(|b| refs::remote_main_ref(b)));
    let drafts = want.drafts.then(|| repo.common_dir.join("refs/aigit/v"));
    let mut scanned = None;
    let mut known: BTreeSet<_> = previous.values().cloned().collect();
    let mut initial = true;
    loop {
        if let Some(root) = &drafts {
            watch.draft_dirs(root, &mut scanned)?;
        }
        let mut current = repo.list_refs_many(&roots)?;
        current.retain(|name, _| want.includes(name));
        if initial || current != previous {
            let changes = changes(&previous, &current);
            let data = pack(repo, &known, &changes)?;
            let batch = Batch {
                protocol: PROTOCOL,
                changes,
                pack_bytes: data.len(),
            };
            serde_json::to_writer(&mut out, &batch)?;
            out.write_all(b"\n")?;
            out.write_all(&data)?;
            out.flush()?;
            if once && !initial {
                return Ok(());
            }
            if received.recv().is_err() {
                return Ok(());
            }
            known.extend(batch.changes.into_values().filter_map(|change| change.new));
            previous = current;
            initial = false;
        }
        if !idle::wait(&mut watch, &closed, &received) {
            return Ok(());
        }
    }
}
