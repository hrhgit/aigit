//! Subagent registry (`session.agents`), word ownership resolution, actor roles,
//! and unified agent cleanup (`forget_agent`). Per-agent file `seen`/`writers`
//! LRU tracking lives in [`super::agents_seen`].
//!
//! `session.agents` (`id -> {parent, last_seen, ended, lineage_unknown}`) is the
//! single source of truth for which subagents are alive and who sits above whom.
//! Other tables (`holds`, `last_files`, `writers`, `words.owner`) only reference
//! agent ids and never participate in deciding liveness.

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
        if id.is_empty() || id == MAIN {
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
            None => (MAIN.to_string(), lineage_unknown),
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

    /// Whose a word on `paths` is: whoever changed them (exact file or any
    /// file under a directory prefix); several agents: the nearest one above
    /// all of them; nobody: not decided yet.
    pub fn owner_of(&self, paths: &[String]) -> Option<String> {
        let mut owners: Vec<&String> = Vec::new();
        for p in paths {
            if let Some(w) = self.session.writers.get(p) {
                owners.push(w);
            }
            let prefix = format!("{p}/");
            for (k, w) in self.session.writers.range(prefix.clone()..) {
                if !k.starts_with(&prefix) {
                    break;
                }
                owners.push(w);
            }
        }
        owners.sort();
        owners.dedup();
        let first = owners.first()?;
        let common = self
            .chain(first)
            .into_iter()
            .find(|a| owners.iter().all(|o| self.chain(o).contains(a)));
        Some(common.unwrap_or_else(|| MAIN.into()))
    }

    /// An agent and those above it, nearest first, ending with the main
    /// agent. Above a subagent whose superior is unknown, only the main
    /// agent is known.
    pub fn chain(&self, agent: &str) -> Vec<String> {
        let mut out = vec![agent.to_string()];
        let mut at = agent;
        while at != MAIN && out.len() <= 32 {
            at = self
                .session
                .agents
                .entry(at)
                .map_or(MAIN, |e| e.parent.as_str());
            if out.iter().any(|a| a == at) {
                break;
            }
            out.push(at.to_string());
        }
        if !out.iter().any(|a| a == MAIN) {
            out.push(MAIN.into());
        }
        out
    }

    /// `agent` is told words owned by `owner`: its own, those of agents
    /// below it, and words nobody owns yet. Zero-allocation walk matching `chain`.
    pub fn hears(&self, agent: &str, owner: Option<&str>) -> bool {
        let Some(owner) = owner else {
            return true;
        };
        if owner == agent || agent == MAIN {
            return true;
        }
        let mut at = owner;
        for _ in 0..32 {
            if at == MAIN {
                return false;
            }
            at = self
                .session
                .agents
                .entry(at)
                .map_or(MAIN, |e| e.parent.as_str());
            if at == agent {
                return true;
            }
        }
        false
    }

    /// Nearest living superior above `agent` (skipping ended ancestors), falling back to `MAIN`.
    pub fn live_heir(&self, agent: &str) -> String {
        let start = self
            .session
            .agents
            .entry(agent)
            .map_or(MAIN, |e| e.parent.as_str());
        self.resolve_live_heir(agent, start)
    }

    fn resolve_live_heir(&self, agent: &str, preferred: &str) -> String {
        let mut at = preferred;
        for _ in 0..32 {
            if at.is_empty() || at == MAIN || at == agent {
                return MAIN.to_string();
            }
            match self.session.agents.entry(at) {
                Some(entry) if !entry.ended => return at.to_string(),
                Some(entry) => at = entry.parent.as_str(),
                None => return at.to_string(),
            }
        }
        MAIN.to_string()
    }

    /// The single cleanup function for removing a subagent's data across all
    /// tables: hands its todos to `heir`, drops its notes, transfers `writers`,
    /// and clears its `seen`, `last_files`, `holds`, and `agent_heads`.
    fn clear_agent_data(&mut self, agent: &str, heir: &str) {
        let at = now();
        self.inbox.notes.retain_mut(|w| {
            if w.owner.as_deref() != Some(agent) {
                return true;
            }
            if w.todo {
                w.owner = Some(heir.to_string());
                w.due.clear();
                w.set_due_tree(None);
                return true;
            }
            drop_note(w, at)
        });
        let mut writers_changed = false;
        for writer in self.session.writers.values_mut() {
            if writer == agent {
                *writer = heir.to_string();
                writers_changed = true;
            }
        }
        let removed_seen = self.session.seen.remove(agent).is_some();
        let removed_order = self.session.seen_order.remove(agent).is_some();
        if writers_changed || removed_seen || removed_order {
            self.session.seen_dirty = true;
        }
        self.session.last_files.remove(agent);
        self.session.holds.retain(|h| h.agent != agent);
        self.session.agent_heads.remove(agent);
    }

    /// Completely forget `id`: clean up all its data across every table,
    /// hand its todos to its living superior, reparent any remaining children,
    /// and remove its entry from `session.agents`.
    pub fn forget_agent(&mut self, id: &str) {
        let heir = self.live_heir(id);
        self.forget_agent_to(id, &heir);
    }

    fn forget_agent_to(&mut self, id: &str, heir: &str) {
        self.clear_agent_data(id, heir);
        self.session.agents.remove(id);
        for entry in self.session.agents.values_mut() {
            if entry.parent == id {
                entry.parent = heir.to_string();
            }
        }
    }

    /// Mark a subagent finished: run the unified cleanup (handing todos to its
    /// nearest living superior `heir` and dropping notes/side-data) and record
    /// `ended = true` in `session.agents` so descendant lineage stays intact
    /// until evicted or the session ends.
    pub fn end_agent(&mut self, agent: &str, heir: &str) {
        let resolved = self.resolve_live_heir(agent, heir);
        self.clear_agent_data(agent, &resolved);
        if let Some(entry) = self.session.agents.entry_mut(agent) {
            entry.ended = true;
        }
    }

    /// Determine whether the actor of `event` owns this workdir's full turn-end
    /// lifecycle (`Lead`) or shares it with a live main session, live superior,
    /// or another live sibling subagent (`Helper`). Reads ONLY `session.agents`.
    pub fn actor_role(&self, event: &HookEvent, at: u64) -> ActorRole {
        let _ = at;
        if event.subagent.is_none() {
            return ActorRole::Lead {
                id: MAIN.to_string(),
                is_subagent: false,
            };
        }
        let agent = super::delivery::note::agent_of(event);
        if self.session.id.is_some() && self.session.ended.is_none() {
            return ActorRole::Helper(agent);
        }
        let has_live_superior = self.chain(&agent).into_iter().any(|sup| {
            sup != agent && sup != MAIN && self.session.agents.entry(&sup).is_some_and(|e| !e.ended)
        });
        if has_live_superior {
            return ActorRole::Helper(agent);
        }
        let has_live_sibling = self
            .session
            .agents
            .iter()
            .any(|(other, e)| !e.ended && other != &agent && !self.hears(&agent, Some(other)));
        if has_live_sibling {
            ActorRole::Helper(agent)
        } else {
            ActorRole::Lead {
                id: agent,
                is_subagent: true,
            }
        }
    }

    /// Forget every subagent in `session.agents` except `keep`, handing their
    /// todos and writers to `keep`.
    pub fn forget_other_agents(&mut self, keep: &str) {
        let subs: Vec<String> = self
            .session
            .agents
            .keys()
            .filter(|id| id.as_str() != MAIN && id.as_str() != keep)
            .cloned()
            .collect();
        for sub in subs {
            self.forget_agent_to(&sub, keep);
        }
    }

    /// Every subagent in `session.agents` is over: forget all of them to `MAIN`.
    pub fn end_subagents(&mut self) {
        self.forget_other_agents(MAIN);
    }

    /// Drop one-step-late windows and unattached one-shot core notes when a
    /// turn or session ends.
    pub fn clear_due(&mut self) {
        self.inbox.notes.retain(|w| {
            !(w.from == super::delivery::note::CORE && !w.todo && w.paths.is_empty() && !w.keep)
        });
        for w in &mut self.inbox.notes {
            w.due.clear();
            w.set_due_tree(None);
        }
    }

    /// The session ended: end all subagents, drop session notes, clear pending
    /// `due`/`due_tree` on remaining todos, and reset session scope.
    pub fn close_session(&mut self) {
        self.end_subagents();
        let at = now();
        self.inbox.notes.retain_mut(|w| {
            // No receipt from the ended generation can still be confirmed.
            w.pending = None;
            w.waking_until = None;
            w.wake_unconfirmed = false;
            if super::reverted::is_note(w) {
                if w.finished() {
                    return drop_note(w, at);
                }
                if !w.due_next_turn {
                    w.todo = false;
                }
                w.due.clear();
                w.set_due_tree(None);
                true
            } else if w.todo {
                w.due.clear();
                w.set_due_tree(None);
                true
            } else {
                drop_note(w, at)
            }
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
    fn owners_and_who_hears() {
        let mut s = DirState::fresh("/w");
        s.register_agent("a", None, true, false, 1);
        s.register_agent("b", Some("a"), false, false, 2);
        s.register_agent("c", None, true, false, 3);
        s.wrote("b", &["x".into()]);
        s.wrote("a", &["y".into()]);
        s.wrote("c", &["z".into()]);

        assert_eq!(s.owner_of(&["x".into()]).as_deref(), Some("b"));
        assert_eq!(s.owner_of(&["x".into(), "y".into()]).as_deref(), Some("a"));
        assert_eq!(s.owner_of(&["x".into(), "z".into()]).as_deref(), Some(MAIN));
        assert_eq!(s.owner_of(&["untouched".into()]), None);

        assert!(s.hears("b", Some("b")));
        assert!(s.hears("a", Some("b")));
        assert!(s.hears(MAIN, Some("b")));
        assert!(!s.hears("c", Some("b")));
        assert!(!s.hears("b", Some("a")));
        assert!(!s.hears("b", Some(MAIN)));
        assert!(s.hears("b", None));
    }

    #[test]
    fn a_subagent_ending_hands_todos_up_and_drops_notes() {
        let mut s = DirState::fresh("/w");
        s.register_agent("a", None, true, false, 1);
        s.register_agent("b", Some("a"), false, false, 2);
        s.wrote("b", &["x".into()]);
        s.note_seen("b", "h1", &["x".into()]);
        s.note_seen(MAIN, "h1", &["m".into()]);
        s.set_last_files("b", vec!["x".into()]);
        s.set_last_files(MAIN, vec!["m".into()]);
        s.put(
            Note::new(TELL, "t", true, vec!["x".into()], "do".into()),
            false,
        );
        s.put(
            Note::new(TELL, "n", false, vec!["x".into()], "fyi".into()),
            false,
        );

        s.end_agent("b", "a");
        assert_eq!(s.note(TELL, "t").unwrap().owner.as_deref(), Some("a"));
        assert!(s.note(TELL, "n").unwrap().finished());
        assert_eq!(s.session.writers.get("x").map(String::as_str), Some("a"));
        assert!(s.session.agents.entry("b").unwrap().ended);
        assert!(!s.session.seen.contains_key("b"));
        assert!(s.session.seen.contains_key(MAIN));
        assert!(!s.session.last_files.contains_key("b"));
        assert!(s.session.last_files.contains_key(MAIN));
    }

    #[test]
    fn hears_matches_chain_including_cycles_and_unknown_parent() {
        let mut s = DirState::fresh("/w");
        s.register_agent("a", None, true, false, 1);
        s.register_agent("b", Some("a"), false, false, 2);
        s.register_agent("c", Some("b"), false, false, 3);
        s.register_agent("x", Some("y"), false, false, 4);
        s.register_agent("y", Some("x"), false, false, 5);
        let agents = [MAIN, "a", "b", "c", "x", "y", "orphan"];
        for &actor in &agents {
            assert!(s.hears(actor, None));
            for &owner in &agents {
                let expected = s.chain(owner).iter().any(|a| a == actor);
                assert_eq!(
                    s.hears(actor, Some(owner)),
                    expected,
                    "actor={actor} owner={owner}"
                );
            }
        }
    }

    #[test]
    fn eviction_prefers_ended_oldest_and_protects_intermediate_parents() {
        let mut s = DirState::fresh("/w");
        s.register_agent("GP", None, true, false, 1);
        s.register_agent("P", Some("GP"), false, false, 2);
        s.register_agent("G", Some("P"), false, false, 3);
        // Mark P ended at t=2: it STILL has descendant G in the table so MUST NOT be evicted!
        s.end_agent("P", "GP");
        s.register_agent("old-ended", None, true, false, 10);
        s.end_agent("old-ended", MAIN);
        s.register_agent("newer-ended", None, true, false, 20);
        s.end_agent("newer-ended", MAIN);
        for i in 0..(MAX_AGENTS - 5) {
            s.register_agent(&format!("live-{i:04}"), None, true, false, 100 + i as u64);
        }
        assert_eq!(s.session.agents.len(), MAX_AGENTS);

        // Inserting one more evicts `old-ended` first (oldest ended leaf), NOT `P`!
        s.register_agent("extra-1", None, true, false, 999);
        assert!(!s.session.agents.contains_key("old-ended"));
        assert!(s.session.agents.contains_key("P"));
        assert!(s.hears("GP", Some("G")));

        // Next insertion evicts `newer-ended`, still preserving `P`!
        s.register_agent("extra-2", None, true, false, 1000);
        assert!(!s.session.agents.contains_key("newer-ended"));
        assert!(s.session.agents.contains_key("P"));
        assert!(s.hears("GP", Some("G")));
    }
}
