//! The directory has one roster. The selected root is the cursor for a hook,
//! not an owner. Durable actor keys never depend on the cursor's position.
use crate::contract::HookEvent;
use crate::core::delivery::note::{MAIN, agent_of};
use crate::core::state::{DirState, Root, Session};

impl DirState {
    pub fn close_root(&mut self, at: u64) {
        let slot = self.session.slot;
        let mut keys = self
            .session
            .agents
            .keys()
            .filter(|k| Session::actor_slot(k) == slot)
            .cloned()
            .collect::<Vec<_>>();
        keys.push(self.session.scoped(MAIN));
        let files = self
            .session
            .writers
            .iter()
            .chain(&self.session.during)
            .filter(|(_, writer)| Session::actor_slot(writer) == slot)
            .map(|(path, _)| path.clone())
            .collect::<Vec<_>>();
        self.forget_writers(&files);
        let mut left = Vec::new();
        for note in &mut self.inbox.notes {
            if note.slot == Some(slot) {
                note.slot = None;
                note.reset_delivery();
                if crate::core::reverted::is_note(note) && !note.finished() {
                    left.extend(crate::core::reverted::author_left(note));
                }
            } else {
                note.pending.retain(|p| p.slot != slot);
            }
        }
        self.inbox.notes.extend(left);
        for key in keys {
            self.withdraw(
                crate::core::delivery::note::CORE,
                &crate::core::caught_up::key_for(&key),
            );
            self.session.writing.remove(&key);
            self.forget_agent(&key);
        }
        self.session.ended = Some(at);
        self.session.idle = Default::default();
        self.session.reminded = None;
        self.session.wake_to = None;
        self.session.last_write_hook_tool = None;
    }
}

impl Session {
    pub fn roots(&self) -> impl Iterator<Item = &Root> {
        std::iter::once(&self.current).chain(&self.peers)
    }

    pub fn select_root(&mut self, host: Option<&str>, id: Option<&str>) -> bool {
        let matches = |r: &Root| r.host.as_deref() == host && r.id.as_deref() == id;
        if matches(&self.current) {
            return true;
        }
        let Some(index) = self.peers.iter().position(matches) else {
            return false;
        };
        std::mem::swap(&mut self.current, &mut self.peers[index]);
        true
    }

    pub fn select_event(&mut self, event: &HookEvent) -> bool {
        self.select_root(Some(&event.host), event.session.as_deref())
    }

    pub(super) fn add_root(&mut self, event: &HookEvent) {
        let slot = self.roots().map(|r| r.slot).max().unwrap_or_default() + 1;
        let root = Root {
            slot,
            id: event.session.clone(),
            host: Some(event.host.clone()),
            ..Default::default()
        };
        self.peers.push(std::mem::replace(&mut self.current, root));
    }

    pub fn log_owner(&self) -> Option<String> {
        self.sidecar_id().clone().or_else(|| self.looklog_tag())
    }

    pub fn sidecar_id(&self) -> &Option<String> {
        &self
            .roots()
            .find(|root| root.slot == 0)
            .unwrap_or(&self.current)
            .id
    }

    pub fn scoped(&self, local: &str) -> String {
        if self.slot == 0 {
            local.to_owned()
        } else {
            format!("\0{}/{}", self.slot, local)
        }
    }

    pub fn actor(&self, event: &HookEvent) -> String {
        let local = agent_of(event);
        if self.slot == 0 {
            local
        } else {
            self.scoped(&local)
        }
    }

    pub fn actor_slot(key: &str) -> u64 {
        Self::parts(key).0
    }
    pub fn local_actor(key: &str) -> &str {
        Self::parts(key).1
    }
    fn parts(key: &str) -> (u64, &str) {
        if let Some((slot, local)) = key.strip_prefix('\0').and_then(|s| s.split_once('/'))
            && let Ok(slot) = slot.parse()
        {
            return (slot, local);
        }
        (0, key)
    }

    pub fn recipient<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        let (slot, local) = Self::parts(key);
        let root = self.roots().find(|r| r.slot == slot && r.ended.is_none())?;
        if local.is_empty() {
            return Some(root.id.as_deref().unwrap_or(MAIN));
        }
        self.agents.entry(key).filter(|a| !a.ended).map(|_| local)
    }

    pub fn recipient_slot(&self, id: &str, paths: &[String]) -> Option<u64> {
        for path in paths {
            if let Some(key) = self.writers.get(path)
                && self.recipient(key) == Some(id)
            {
                return Some(Self::parts(key).0);
            }
        }
        self.roots()
            .filter(|r| r.ended.is_none())
            .find(|r| r.id.as_deref() == Some(id))
            .map(|r| r.slot)
            .or_else(|| {
                self.agents
                    .keys()
                    .find(|k| self.recipient(k) == Some(id))
                    .map(|k| Self::parts(k).0)
            })
    }

    pub fn mark_writing(&mut self, agent: &str, at: u64, secs: u64) {
        self.writing
            .insert(agent.to_owned(), at.saturating_add(secs));
    }

    pub fn other_writer(&self, at: u64) -> bool {
        self.writing
            .iter()
            .any(|(id, until)| Self::actor_slot(id) != self.slot && *until >= at)
            || self.holds.iter().any(|h| {
                h.is_open_task(at)
                    && !crate::core::hold::is_visitor_agent(&h.agent)
                    && Self::actor_slot(&h.agent) != self.slot
            })
    }

    pub fn active(&self) -> bool {
        self.roots().any(|r| r.ended.is_none())
    }

    pub fn select_active(&mut self) {
        if self.ended.is_some()
            && let Some(root) = self.peers.iter_mut().find(|r| r.ended.is_none())
        {
            std::mem::swap(&mut self.current, root);
        }
    }
}
