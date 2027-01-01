//! 读线程只存 Git 对象。验完一整批才把引用变化交给同步程序。
use super::slot::{Pending, Update};
use crate::daemon_support::log_daemon;
use crate::manifest::{Manifest, ParsedManifest};
use crate::{Repo, Result, err, manifest, refs};
use aigit_multi_kit::notify::{
    Batch, Event, PROTOCOL, Selection, Signal, Subscribe, Tips, received,
};
use aigit_plugin_kit::log::Level;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, ChildStdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

/// 一批收了这么久就记下来，状态里也说明正在接收。
pub(super) const SLOW: Duration = Duration::from_secs(5);

pub(super) enum Message {
    Update(Update),
    Incompatible(u64),
    Invalid(String),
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
    let missing: BTreeSet<_> = crate::sources::missing_objects(repo, have.values())?
        .into_iter()
        .collect();
    have.retain(|_, oid| !missing.contains(oid));
    Ok(have)
}

pub(super) fn read(
    repo: Repo,
    mut input: ChildStdin,
    output: ChildStdout,
    request: Subscribe,
    sender: SyncSender<Message>,
    // 正在收的这一批从什么时候开始，0 表示没有在收。
    receiving: Arc<AtomicI64>,
    machine: &str,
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
    // 仅表示这条连接已核实的前缀。同步轮有自己的位置，本机推送也不改这里。
    let mut verified = request.have;
    let mut pending = Pending::default();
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
        receiving.store(crate::now(), Ordering::Relaxed);
        let started = Instant::now();
        let accepted = accept(&repo, &request.want, &verified, &batch, &mut reader);
        receiving.store(0, Ordering::Relaxed);
        let sheet = match accepted {
            Ok(sheet) => sheet.filter(|s| s.machine != machine),
            Err(error) => {
                let _ = sender.send(Message::Invalid(error.message));
                return Ok(());
            }
        };
        if started.elapsed() >= SLOW {
            log_daemon(
                &repo,
                Level::Info,
                Some("slow_batch"),
                &format!(
                    "收一批变化用了 {} 毫秒：{} 个引用，{} 字节",
                    started.elapsed().as_millis(),
                    batch.changes.len(),
                    batch.pack_bytes
                ),
            );
        }
        for (name, change) in &batch.changes {
            if let Some(oid) = &change.new {
                verified.insert(name.clone(), oid.clone());
            } else {
                verified.remove(name);
            }
        }
        if !pending.submit(&sender, batch, sheet) {
            return Ok(());
        }
        received(&mut input)?;
    }
}

fn accept(
    repo: &Repo,
    want: &Selection,
    verified: &Tips,
    batch: &Batch,
    reader: &mut impl Read,
) -> Result<Option<Box<Manifest>>> {
    let mut commits = Vec::new();
    let mut sheets = Vec::new();
    let mut machines = Vec::new();
    for (name, change) in &batch.changes {
        if !want.includes(name) || change.old == change.new {
            return err("notify", "订阅引用或旧值不符");
        }
        if verified.get(name) != change.old.as_ref() {
            return err("notify", "收到的旧提交号和上一批接不上");
        }
        if let Some(oid) = &change.new {
            if !matches!(oid.len(), 40 | 64)
                || !oid.bytes().all(|b| b.is_ascii_hexdigit())
                || refs::parse_version_ref(name).is_some_and(|(_, version)| version != oid)
            {
                return err("notify", "订阅提交号不符");
            }
            commits.push(oid);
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
        store_pack(repo, &pack)?;
    }
    let records = manifest::read_commits_batch(repo, &sheets)?;
    let mut seen_facts = BTreeSet::new();
    let mut facts = Vec::new();
    for (machine, sheet) in machines.into_iter().zip(&records) {
        let sheet = sheet.as_ref().map_err(Clone::clone)?;
        let owner = match sheet {
            ParsedManifest::Active(record) => &record.machine,
            ParsedManifest::Forgotten(record) => &record.machine,
            ParsedManifest::UnsupportedFormat { .. } => continue,
        };
        if owner != machine {
            return err("notify", "现状单的机器号与订阅引用不符");
        }
        if let ParsedManifest::Active(record) = sheet {
            facts.extend(record.fact_entries().filter(|(_, name)| {
                seen_facts.insert((&record.facts[*name], &record.parts.fact_parts[*name]))
            }));
            if want.drafts {
                commits.extend(
                    record
                        .changes
                        .values()
                        .filter_map(|entry| entry.latest.as_ref()),
                );
                commits.extend(record.pinned_versions());
            }
        }
    }
    let mut reader = manifest::FactReader::for_read(repo, facts.iter().copied());
    for (record, name) in facts {
        reader.read(record, name)?;
    }
    // 草稿引用、现状单和指定版可以指向同一个提交。引用逐条验，提交按号验一次。
    if !crate::sources::missing_objects(repo, commits.into_iter())?.is_empty() {
        return err("notify", "订阅包缺少提交");
    }
    if want.facts
        && batch.changes.len() == 1
        && let Some(Ok(ParsedManifest::Active(sheet))) = records.into_iter().next()
        && !sheet.facts.is_empty()
    {
        return Ok(Some(sheet));
    }
    Ok(None)
}

// 和 Git 的 fetch.unpackLimit 默认值一样，小批次直接解成松散对象。
fn store_pack(repo: &Repo, pack: &[u8]) -> Result<()> {
    const UNPACK_LIMIT: u32 = 100;
    let object_count = pack
        .get(8..12)
        .map(|bytes| u32::from_be_bytes(bytes.try_into().expect("four bytes")));
    let args: &[&str] = if object_count.is_some_and(|count| count < UNPACK_LIMIT) {
        &["unpack-objects", "--strict", "-q"]
    } else {
        &["index-pack", "--stdin", "--fix-thin", "--strict"]
    };
    repo.run_input(args, Some(pack))?
        .checked(|| "核对订阅包".into())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_plugin_kit::git::{command, output};

    // Multi.Pipe.backlog 4。每批都等上一份回执，直到读完才允许同步轮取件。
    // 收件只说明对象已核实，不能用于宣称跟踪引用已更新。
    #[cfg(unix)]
    #[test]
    fn transport_receipts_precede_application() {
        use std::process::{Command, Stdio};

        let lab = aigit_test_kit::TestRepo::scratch("multi", "receipt-before-sync");
        lab.git(&lab.root, &["init", "-q", "-b", "objects", "repo"]);
        lab.append_gitconfig("[user]\nname = tester\nemail = tester@example.invalid\n");
        let commits: Vec<_> = (10..=14)
            .map(|n| {
                lab.git(
                    &lab.repo,
                    &["commit", "--allow-empty", "-qm", &n.to_string()],
                );
                lab.git(&lab.repo, &["rev-parse", "HEAD"])
            })
            .collect();
        let tracking = refs::local_shared_main_ref("origin", "main");
        lab.git(&lab.repo, &["update-ref", &tracking, &commits[0]]);
        let name = "refs/heads/main";
        let frames = commits.windows(2).map(|pair| {
            serde_json::json!({
                "protocol": PROTOCOL, "pack_bytes": 0,
                "changes": {(name): {"old": pair[0], "new": pair[1]}}
            })
            .to_string()
        });
        let mut peer = Command::new("sh")
            .current_dir(&lab.root)
            .args([
                "-ec",
                r#"
                printf '%s\n' "$1"
                shift
                IFS= read -r request
                for batch do
                    printf '%s\n' "$batch"
                    IFS= read -r ack
                    printf '%s\n' "$ack" >> receipts
                done
            "#,
                "peer",
            ])
            .arg(serde_json::json!({"protocol": PROTOCOL, "event": "ready"}).to_string())
            .args(frames)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = Subscribe {
            protocol: PROTOCOL,
            want: Selection {
                branch: "main".into(),
                candidate: None,
                machines: false,
                facts: false,
                drafts: false,
            },
            have: Tips::from([(name.into(), commits[0].clone())]),
        };
        // 给足四个位置，保留原来的四份回执先于取件的对照。正式连接另测。
        let (sender, updates) = std::sync::mpsc::sync_channel(4);
        read(
            Repo::discover(&lab.repo).unwrap(),
            peer.stdin.take().unwrap(),
            peer.stdout.take().unwrap(),
            request,
            sender,
            Arc::new(AtomicI64::new(0)),
            "local",
        )
        .unwrap();
        assert!(peer.wait().unwrap().success());
        let receipts = std::fs::read_to_string(lab.root.join("receipts")).unwrap();
        assert_eq!(receipts.lines().count(), 4);
        for line in receipts.lines() {
            let ack: Signal = serde_json::from_str(line).unwrap();
            assert_eq!(ack.protocol, PROTOCOL);
            assert!(matches!(ack.event, Event::Received));
        }
        assert_eq!(lab.git(&lab.repo, &["rev-parse", &tracking]), commits[0]);
        for pair in commits.windows(2) {
            let Message::Update(batch) = updates.recv().unwrap() else {
                panic!("expected verified update")
            };
            let batch = batch.take();
            assert_eq!(batch.changes[name].old.as_ref(), Some(&pair[0]));
            assert_eq!(batch.changes[name].new.as_ref(), Some(&pair[1]));
        }
        assert!(updates.recv().is_err());
    }

    #[test]
    fn repeated_small_subscription_packs_stay_loose_and_are_verified() {
        let lab = aigit_test_kit::TestRepo::scratch("multi", "packed-batch");
        let sender = lab.root.join("sender");
        let receiver = lab.root.join("receiver");
        for path in [&sender, &receiver] {
            std::fs::create_dir(path).unwrap();
            output(command(path).args(["init", "-q"]), None)
                .unwrap()
                .checked(|| "git init".into())
                .unwrap();
        }
        let source = Repo::discover(&sender).unwrap();
        let target = Repo::discover(&receiver).unwrap();
        for contents in [b"first".as_slice(), b"second"] {
            let oid = source
                .run_input(&["hash-object", "-w", "--stdin"], Some(contents))
                .unwrap()
                .checked(|| "hash object".into())
                .unwrap()
                .text();
            let pack = source
                .run_input(&["pack-objects", "--stdout"], Some(oid.as_bytes()))
                .unwrap()
                .checked(|| "pack object".into())
                .unwrap()
                .stdout;
            store_pack(&target, &pack).unwrap();
            assert_eq!(
                target.checked(&["cat-file", "blob", &oid]).unwrap().stdout,
                contents
            );
            let mut damaged = pack;
            *damaged.last_mut().unwrap() ^= 1;
            assert!(store_pack(&target, &damaged).is_err());
        }
        assert_eq!(
            std::fs::read_dir(target.common_dir.join("objects/pack"))
                .unwrap()
                .count(),
            0
        );
    }
}
