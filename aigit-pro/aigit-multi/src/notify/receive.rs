//! 读线程只存 Git 对象。验完一整批才把引用变化交给同步程序。
use crate::manifest::ParsedManifest;
use crate::{Repo, Result, err, manifest, refs};
use aigit_multi_kit::notify::{Batch, Event, PROTOCOL, Selection, Signal, Subscribe, Tips};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, ChildStdout};
use std::sync::mpsc::SyncSender;

pub(super) enum Message {
    Update(Batch),
    Incompatible(u64),
    Invalid,
}

pub(super) fn baseline(
    repo: &Repo,
    remote: &str,
    want: &Selection,
    mut have: Tips,
) -> Result<Tips> {
    let main = refs::local_shared_main_ref(remote, &want.branch);
    let seen = refs::local_seen_machines_prefix(remote);
    let drafts = refs::local_remote_versions_prefix(remote);
    let mut paths = vec![main.as_str()];
    if want.machines {
        paths.push(&seen);
    }
    if want.drafts {
        paths.push(&drafts);
        paths.push("refs/aigit/v/");
    }
    for (name, oid) in repo.list_refs_many(&paths)? {
        let key = if name == main {
            refs::remote_main_ref(&want.branch)
        } else if let Some(machine) = refs::parse_prefixed_machine(&seen, &name) {
            refs::machine_ref(machine)
        } else if let Some((id, version)) = refs::parse_remote_version_ref(remote, &name) {
            refs::version_ref(id, version)
        } else {
            name
        };
        if want.includes(&key) {
            have.insert(key, oid);
        }
    }
    let missing = repo.missing_commits(&have.values().cloned().collect::<Vec<_>>())?;
    have.retain(|_, oid| !missing.contains(oid));
    Ok(have)
}

pub(super) fn read(
    repo: Repo,
    mut input: ChildStdin,
    output: ChildStdout,
    request: Subscribe,
    sender: SyncSender<Message>,
) -> Result<()> {
    let mut reader = BufReader::new(output);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let hello: serde_json::Value = serde_json::from_str(&line)?;
    if let Some(version) = hello["protocol"].as_u64()
        && version != u64::from(PROTOCOL)
    {
        let _ = sender.send(Message::Incompatible(version));
        return Ok(());
    }
    let Signal {
        event: Event::Ready,
        ..
    } = serde_json::from_value(hello)?
    else {
        return err("notify", "订阅端未就绪");
    };
    let mut bytes = serde_json::to_vec(&request)?;
    bytes.push(b'\n');
    input.write_all(&bytes)?;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let batch: Batch = serde_json::from_str(&line)?;
        if batch.protocol != PROTOCOL {
            let _ = sender.send(Message::Incompatible(batch.protocol.into()));
            return Ok(());
        }
        if accept(&repo, &request.want, &batch, &mut reader).is_err() {
            let _ = sender.send(Message::Invalid);
            return Ok(());
        }
        if sender.send(Message::Update(batch)).is_err() {
            return Ok(());
        }
    }
}

fn accept(repo: &Repo, want: &Selection, batch: &Batch, reader: &mut impl Read) -> Result<()> {
    let mut commits = Vec::new();
    let mut sheets = Vec::new();
    let mut machines = Vec::new();
    for (name, change) in &batch.changes {
        if !want.includes(name) || change.old == change.new {
            return err("notify", "订阅引用或旧值不符");
        }
        if let Some(oid) = &change.new {
            if !matches!(oid.len(), 40 | 64)
                || !oid.bytes().all(|b| b.is_ascii_hexdigit())
                || refs::parse_version_ref(name).is_some_and(|(_, version)| version != oid)
            {
                return err("notify", "订阅提交号不符");
            }
            commits.push(oid.clone());
            if let Some(machine) = refs::parse_machine_ref(name) {
                machines.push(machine);
                sheets.push(oid.as_str());
            }
        }
    }
    if batch.pack_bytes != 0 {
        let mut pack = Vec::new();
        reader
            .take(batch.pack_bytes as u64)
            .read_to_end(&mut pack)?;
        if pack.len() != batch.pack_bytes {
            return err("notify", "订阅包中断");
        }
        repo.run_input(
            &["index-pack", "--stdin", "--fix-thin", "--strict"],
            Some(&pack),
        )?
        .checked(|| "核对订阅包".into())?;
    }
    let records = manifest::read_commits_batch(repo, &sheets)?;
    for (machine, sheet) in machines.into_iter().zip(records) {
        let sheet = sheet?;
        let owner = match &sheet {
            ParsedManifest::Active(record) => &record.machine,
            ParsedManifest::Forgotten(record) => &record.machine,
            ParsedManifest::UnsupportedFormat { .. } => continue,
        };
        if owner != machine {
            return err("notify", "现状单的机器号与订阅引用不符");
        }
        if let ParsedManifest::Active(record) = sheet {
            for name in record.facts.keys() {
                record.read_fact(repo, name)?;
            }
            if want.drafts {
                commits.extend(
                    record
                        .changes
                        .values()
                        .filter_map(|entry| entry.latest.clone()),
                );
                commits.extend(record.pinned_versions().cloned());
            }
        }
    }
    if !repo.missing_commits(&commits)?.is_empty() {
        return err("notify", "订阅包缺少提交");
    }
    Ok(())
}
