//! 同一来源只有一个排队位置。已验过的完整事实快照可以在取件前更新。
use super::receive::Message;
use crate::manifest::Manifest;
use aigit_multi_kit::notify::Batch;
use std::sync::{Arc, Mutex, Weak, mpsc::SyncSender};

type Snapshot = Mutex<Option<(Batch, Box<Manifest>)>>;

pub(super) enum Update {
    Ordered(Batch),
    Facts(Arc<Snapshot>),
}

impl Update {
    pub(super) fn take(self) -> Batch {
        match self {
            Self::Ordered(batch) => batch,
            Self::Facts(slot) => slot.lock().unwrap().take().expect("one receiver").0,
        }
    }
}

#[derive(Default)]
pub(super) struct Pending(Weak<Snapshot>);

impl Pending {
    pub(super) fn submit(
        &mut self,
        sender: &SyncSender<Message>,
        mut batch: Batch,
        sheet: Option<Box<Manifest>>,
    ) -> bool {
        let previous = std::mem::take(&mut self.0);
        let Some(sheet) = sheet else {
            return sender.send(Message::Update(Update::Ordered(batch))).is_ok();
        };
        // 取走与替换互斥。外面的验包、等待空位和交接都不占这把锁。
        if let Some(slot) = previous.upgrade()
            && let Some((queued, last)) = slot.lock().unwrap().as_mut()
            && sheet.supersedes_facts(last)
            && let Some((name, change)) = batch.changes.iter_mut().next()
            && let Some(prior) = queued.changes.get_mut(name)
            && prior.new == change.old
        {
            change.old = prior.old.take();
            *queued = batch;
            *last = sheet;
            self.0 = previous;
            return true;
        }
        let slot = Arc::new(Mutex::new(Some((batch, sheet))));
        self.0 = Arc::downgrade(&slot);
        sender.send(Message::Update(Update::Facts(slot))).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aigit_multi_kit::notify::{Change, PROTOCOL};
    use std::sync::mpsc::sync_channel;

    fn offer(pending: &mut Pending, sender: &SyncSender<Message>, old: i64, seq: i64) {
        let sheet = serde_json::from_value(serde_json::json!({
            "format": crate::MANIFEST_FORMAT, "machine": "peer", "name": "peer",
            "site": "peer:/lab", "written": seq, "seq": seq, "branch": "main",
            "main": "base", "merge_rules": "rules", "facts": {"cards": seq.to_string()},
            "versions": [], "changes": {}, "landed": {}
        }))
        .unwrap();
        let change = Change {
            old: Some(old.to_string()),
            new: Some(seq.to_string()),
        };
        let batch = Batch {
            protocol: PROTOCOL,
            changes: [(crate::refs::machine_ref("peer"), change)].into(),
            pack_bytes: 0,
        };
        assert!(pending.submit(sender, batch, Some(sheet)));
    }

    #[test]
    fn facts_keep_first_base_and_freeze_at_take() {
        // 多留位置，合并失败时直接比较结果，不阻塞发送方。
        let (sender, receiver) = sync_channel(8);
        let mut pending = Pending::default();
        let take = || {
            let Message::Update(update) = receiver.try_recv().unwrap() else {
                panic!("expected update")
            };
            update.take().changes.pop_first().unwrap().1
        };
        offer(&mut pending, &sender, 0, 1);
        offer(&mut pending, &sender, 1, 2);
        offer(&mut pending, &sender, 2, 3);
        let first = take();
        offer(&mut pending, &sender, 3, 4);
        offer(&mut pending, &sender, 4, 2);
        offer(&mut pending, &sender, 7, 8);
        for (change, old, new) in [
            (first, "0", "3"),
            (take(), "3", "4"),
            (take(), "4", "2"),
            (take(), "7", "8"),
        ] {
            assert_eq!(change.old.as_deref(), Some(old));
            assert_eq!(change.new.as_deref(), Some(new));
        }
        assert!(receiver.try_recv().is_err());
    }
}
