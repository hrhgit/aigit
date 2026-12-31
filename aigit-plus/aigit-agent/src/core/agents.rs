//! Optional actor metadata (`session.agents`) and per-agent file `seen`/`writers`
//! LRU tracking lives in [`super::agents_seen`].
//!
//! `session.agents` (`id -> {parent, last_seen, ended, lineage_unknown}`)
//! records host-provided parent data when available. It is not a routing table.
//! Notes carry their own recipient addresses and are never reassigned here.

use super::delivery::note::{MAIN, drop_note};
use super::run::now;
use super::state::DirState;
use crate::contract::HookEvent;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

/// One subagent registered in `session.agents`: its parent, last hook time,
/// whether it has ended, and whether host lineage lookup failed (cached so
/// subsequent hooks do not re-scan host storage).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentEntry {
    /// Direct superior (`""` = main agent).
    pub parent: String,
    /// When a hook from this subagent was last observed.
    pub last_seen: u64,
    /// Whether this subagent has finished.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ended: bool,
    /// True when host lineage could not be resolved on disk.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub lineage_unknown: bool,
}

/// Unique subagent registry for a directory (`id -> {parent, last_seen, ended}`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentRegistry(pub BTreeMap<String, AgentEntry>);

impl AgentRegistry {
    pub fn entry(&self, id: &str) -> Option<&AgentEntry> {
        self.0.get(id)
    }

    pub fn entry_mut(&mut self, id: &str) -> Option<&mut AgentEntry> {
        self.0.get_mut(id)
    }

    pub fn contains_key(&self, id: &str) -> bool {
        self.0.contains_key(id)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn insert(&mut self, id: String, entry: AgentEntry) -> Option<AgentEntry> {
        self.0.insert(id, entry)
    }

    pub fn remove(&mut self, id: &str) -> Option<AgentEntry> {
        self.0.remove(id)
    }

    pub fn iter(&self) -> std::collections::btree_map::Iter<'_, String, AgentEntry> {
        self.0.iter()
    }

    pub fn keys(&self) -> std::collections::btree_map::Keys<'_, String, AgentEntry> {
        self.0.keys()
    }

    pub fn values(&self) -> std::collections::btree_map::Values<'_, String, AgentEntry> {
        self.0.values()
    }

    pub fn values_mut(&mut self) -> std::collections::btree_map::ValuesMut<'_, String, AgentEntry> {
        self.0.values_mut()
    }
}

/// Role of the actor finishing a turn in this workdir.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActorRole {
    /// Owns this workdir's full turn-end lifecycle (main agent or sole live standalone subagent).
    Lead { id: String, is_subagent: bool },
    /// Subagent sharing this workdir with a live main session, a live superior,
    /// or another live sibling subagent: manages only its own holds and todos.
    Helper(String),
}

/// The most subagent entries remembered in `session.agents`.
const MAX_AGENTS: usize = 512;

impl DirState {
    /// Register or update a subagent in `session.agents` on every hook it sends.
    ///
    /// When `parent` / `parent_is_root` is supplied, updates the recorded parent
    /// (normalizing a `parent` equal to `session.id` to `MAIN` so bridges missing
    /// `delegationDepth` never store the main session id as a subagent parent).
    /// When lineage could not be resolved (`lineage_unknown = true`), still
    /// registers the agent with `parent = MAIN` and `lineage_unknown = true` so
    /// later hooks never re-scan host storage.
    pub fn register_agent(
        &mut self,
        id: &str,
        parent: Option<&str>,
        parent_is_root: bool,
        lineage_unknown: bool,
        at: u64,
    ) {
        if super::state::Session::local_actor(id).is_empty() {
            return;
        }
        let resolved_parent = match (parent, parent_is_root) {
            (_, true) => Some(MAIN.to_string()),
            (Some(p), false) if p != id => {
                if self.session.id.as_deref() == Some(p) {
                    Some(MAIN.to_string())
                } else {
                    Some(p.to_string())
                }
            }
            _ => None,
        };
        let resolved_parent = resolved_parent.map(|p| {
            if p.is_empty() {
                self.session.scoped(MAIN)
            } else {
                p
            }
        });
        if let Some(entry) = self.session.agents.entry_mut(id) {
            entry.last_seen = at;
            entry.ended = false;
            if let Some(p) = resolved_parent {
                entry.parent = p;
                entry.lineage_unknown = false;
            }
            return;
        }
        if self.session.agents.len() >= MAX_AGENTS {
            self.evict_one_agent();
        }
        let (parent_val, unknown) = match resolved_parent {
            Some(p) => (p, false),
            None => (self.session.scoped(MAIN), lineage_unknown),
        };
        self.session.agents.insert(
            id.to_string(),
            AgentEntry {
                parent: parent_val,
                last_seen: at,
                ended: false,
                lineage_unknown: unknown,
            },
        );
    }

    /// Evict one entry when `session.agents` reaches [`MAX_AGENTS`]:
    /// prefer ended entries first, oldest `last_seen` first, and never evict an
    /// intermediate parent that still has descendants in the table. Eviction
    /// goes through [`Self::forget_agent`].
    fn evict_one_agent(&mut self) {
        let parents_in_use: HashSet<String> = self
            .session
            .agents
            .values()
            .filter(|e| !e.parent.is_empty())
            .map(|e| e.parent.clone())
            .collect();
        let victim = self
            .session
            .agents
            .iter()
            .filter(|(k, _)| !parents_in_use.contains(k.as_str()))
            .min_by(|(ka, ea), (kb, eb)| {
                (!ea.ended, ea.last_seen, ka).cmp(&(!eb.ended, eb.last_seen, kb))
            })
            .or_else(|| {
                self.session.agents.iter().min_by(|(ka, ea), (kb, eb)| {
                    (!ea.ended, ea.last_seen, ka).cmp(&(!eb.ended, eb.last_seen, kb))
                })
            })
            .map(|(k, _)| k.clone());
        if let Some(v) = victim {
            self.forget_agent(&v);
        }
    }

    /// Remove transient observations for an ended actor. Notes, file writers,
    /// and explicit recipients are deliberately left untouched.
    fn clear_agent_data(&mut self, agent: &str) {
        let removed_seen = self.session.seen.remove(agent).is_some();
        let removed_order = self.session.seen_order.remove(agent).is_some();
        if removed_seen || removed_order {
            self.session.seen_dirty = true;
        }

        self.session.overwrites.retain(|w| w.agent != agent);
        self.session.holds.retain(|h| h.agent != agent);
        self.session.agent_heads.remove(agent);
    }

    /// Drop registry metadata and transient observations without moving notes or file history.
    pub fn forget_agent(&mut self, id: &str) {
        self.clear_agent_data(id);
        self.session.agents.remove(id);
    }

    /// Mark a subagent finished. The address remains valid for notifications,
    /// so no note or writer is moved to another actor.
    pub fn end_agent(&mut self, agent: &str) {
        self.clear_agent_data(agent);
        if let Some(entry) = self.session.agents.entry_mut(agent) {
            entry.ended = true;
        }
    }

    /// Every hook actor has the same turn rights. Parent and sibling metadata
    /// never changes delivery or landing behavior.
    pub fn actor_role(&self, event: &HookEvent, at: u64) -> ActorRole {
        let _ = at;
        let agent = self.session.actor(event);
        ActorRole::Lead {
            id: agent,
            is_subagent: event.subagent.is_some(),
        }
    }

    /// Drop unreturned host results and unattached one-shot core notes when a
    /// turn or session ends.
    pub fn clear_due(&mut self) {
        self.inbox
            .notes
            .retain(|w| !w.for_root(self.session.slot) || w.keep || !w.is_unattached_core_note());
        for w in &mut self.inbox.notes {
            if !w.for_root(self.session.slot) || w.access.is_some() {
                continue;
            }
            w.clear_turn_triggers();
        }
    }

    /// The session ended: drop session notes, clear pending `due`/`due_tree`
    /// on remaining todos, and reset session scope.
    pub fn close_session(&mut self) {
        let at = now();
        self.session.generation += 1;
        if self.session.peers.iter().any(|root| root.ended.is_none()) {
            self.close_root(at);
            return;
        }
        self.inbox.notes.retain_mut(|w| {
            if w.access.is_some() {
                return false;
            }
            // No receipt from the ended generation can still be confirmed.
            w.reset_delivery();
            w.slot = None;
            if super::reverted::is_note(w) {
                if w.finished() {
                    return drop_note(w, at);
                }
                if !w.due_next_turn {
                    w.todo = false;
                }
            } else if !w.todo
                && !w.has_explicit_recipients()
                && w.from != super::delivery::note::TELL
            {
                return drop_note(w, at);
            }
            w.clear_turn_triggers();
            true
        });
        self.session.clear_on_end(at);
        super::landing::on_session_reset(self);
    }
}

#[cfg(test)]
mod tests {
    use super::super::delivery::note::{Note, TELL};
    use super::*;

    #[test]
    fn ending_a_subagent_does_not_move_explicit_notification_addresses() {
        let mut s = DirState::fresh("/w");
        s.register_agent("a", None, true, false, 1);
        s.register_agent("b", Some("a"), false, false, 2);
        s.wrote("b", &["x".into()]);
        s.note_seen("b", "h1", &["x".into()]);
        s.note_seen(MAIN, "h1", &["m".into()]);

        let mut todo = Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            TELL,
            "t",
            true,
            vec!["x".into()],
            "do".into(),
        );
        todo.to_ids(["b"]);
        s.put(todo, false);
        let mut info = Note::new(
            crate::core::delivery::note::RecipientSpec::one(""),
            TELL,
            "n",
            false,
            vec!["x".into()],
            "fyi".into(),
        );
        info.to_ids(["b"]);
        s.put(info, false);

        s.session.id = Some("owner".into());
        assert_eq!(s.writers_for(&["x".into()]), vec!["b"]);
        s.end_agent("b");
        assert!(s.writers_for(&["x".into()]).is_empty());
        assert!(s.responsible(&["x".into()]).matches("owner"));
        assert!(s.note(TELL, "t").unwrap().to.matches("b"));
        assert!(!s.note(TELL, "n").unwrap().finished());
        assert_eq!(s.session.writers.get("x").map(String::as_str), Some("b"));
        assert!(s.session.agents.entry("b").unwrap().ended);
        assert!(!s.session.seen.contains_key("b"));
        assert!(s.session.seen.contains_key(MAIN));
    }

    #[test]
    fn eviction_prefers_ended_oldest_and_protects_intermediate_parents() {
        let mut s = DirState::fresh("/w");
        s.register_agent("GP", None, true, false, 1);
        s.register_agent("P", Some("GP"), false, false, 2);
        s.register_agent("G", Some("P"), false, false, 3);
        // Mark P ended at t=2: it STILL has descendant G in the table so MUST NOT be evicted!
        s.end_agent("P");
        s.register_agent("old-ended", None, true, false, 10);
        s.end_agent("old-ended");
        s.register_agent("newer-ended", None, true, false, 20);
        s.end_agent("newer-ended");
        for i in 0..(MAX_AGENTS - 5) {
            s.register_agent(&format!("live-{i:04}"), None, true, false, 100 + i as u64);
        }
        assert_eq!(s.session.agents.len(), MAX_AGENTS);

        // Inserting one more evicts `old-ended` first (oldest ended leaf), NOT `P`!
        s.register_agent("extra-1", None, true, false, 999);
        assert!(!s.session.agents.contains_key("old-ended"));
        assert!(s.session.agents.contains_key("P"));

        // Next insertion evicts `newer-ended`, still preserving `P`!
        s.register_agent("extra-2", None, true, false, 1000);
        assert!(!s.session.agents.contains_key("newer-ended"));
        assert!(s.session.agents.contains_key("P"));
    }
}
