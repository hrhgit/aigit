//! Subagent registry (`session.agents`), per-agent `seen`/`last_files`/`writers`
//! tracking, word ownership resolution, and unified agent cleanup (`forget_agent`).
//!
//! `session.agents` (`id -> {parent, last_seen, ended, lineage_unknown}`) is the
//! single source of truth for which subagents are alive and who sits above whom.
//! Other tables (`holds`, `last_files`, `writers`, `words.owner`) only reference
//! agent ids and never participate in deciding liveness.

use super::run::now;
use super::state::{AgentEntry, DirState};
use super::word::{MAIN, drop_note};
use crate::contract::HookEvent;
use std::collections::{BTreeMap, HashSet};

/// Role of the actor finishing a turn in this worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActorRole {
    /// Owns this worktree's full turn-end lifecycle (main agent or sole live standalone subagent).
    Lead { id: String, is_subagent: bool },
    /// Subagent sharing this worktree with a live main session, a live superior,
    /// or another live sibling subagent: manages only its own holds and todos.
    Helper(String),
}

/// The most files whose writers (or per-agent seen entries) are remembered.
const MAX_WRITERS: usize = 4096;
/// The most subagent entries remembered in `session.agents`.
const MAX_AGENTS: usize = 512;

/// Pick the oldest eviction victim from `order` (LRU) skipping protected paths,
/// falling back to the first non-protected key in `map` if `order` was incomplete.
fn pick_lru_victim(
    order: &mut Vec<String>,
    map: &BTreeMap<String, String>,
    batch: &[String],
    files: &[String],
) -> Option<String> {
    if let Some(pos) = order
        .iter()
        .position(|k| map.contains_key(k) && !batch.contains(k) && !files.contains(k))
    {
        return Some(order.remove(pos));
    }
    if let Some(pos) = order.iter().position(|k| map.contains_key(k)) {
        return Some(order.remove(pos));
    }
    map.keys()
        .find(|k| !batch.contains(k) && !files.contains(k))
        .or_else(|| map.keys().next())
        .cloned()
}

/// Record `file` as recently used in `order`; returns `true` if `order` changed.
/// To keep repeated hot reads zero-write, files already in the newest half stay put.
fn touch_lru(order: &mut Vec<String>, file: &str, force_new: bool) -> bool {
    if force_new {
        order.push(file.to_string());
        return true;
    }
    if let Some(pos) = order.iter().rposition(|k| k == file) {
        if pos + 1 == order.len() || pos * 2 >= order.len() {
            return false;
        }
        order.remove(pos);
    }
    order.push(file.to_string());
    true
}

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

    /// Record that `agent` read or wrote `files` while `HEAD` was `head`, so
    /// later catch-ups know which files were already in that agent's context.
    /// Evicts by LRU order (`seen_order`).
    pub fn note_seen(&mut self, agent: &str, head: &str, files: &[String]) {
        if head.is_empty() || files.is_empty() {
            return;
        }
        let batch = &self.landing.batch;
        let seen = self.session.seen.entry(agent.to_string()).or_default();
        let order = self
            .session
            .seen_order
            .entry(agent.to_string())
            .or_default();
        let mut dirty = false;
        for file in files {
            if let Some(prev) = seen.get(file) {
                if prev != head {
                    seen.insert(file.clone(), head.to_string());
                    dirty = true;
                }
                if touch_lru(order, file, false) {
                    dirty = true;
                }
                continue;
            }
            if seen.len() >= MAX_WRITERS
                && let Some(victim) = pick_lru_victim(order, seen, batch, files)
            {
                seen.remove(&victim);
            }
            seen.insert(file.clone(), head.to_string());
            touch_lru(order, file, true);
            dirty = true;
        }
        if dirty {
            self.session.seen_dirty = true;
        }
    }

    /// Record the files `agent`'s most recent tool call changed (or clear its
    /// entry when the call changed nothing) for one-step-late delivery.
    pub fn set_last_files(&mut self, agent: &str, files: Vec<String>) {
        if files.is_empty() {
            self.session.last_files.remove(agent);
        } else {
            self.session.last_files.insert(agent.to_string(), files);
        }
    }

    /// `agent` changed `files`. Evicts by LRU order (`writers_order`).
    pub fn wrote(&mut self, agent: &str, files: &[String]) {
        let mut dirty = false;
        for file in files {
            let existed = self.session.writers.contains_key(file);
            if !existed
                && self.session.writers.len() >= MAX_WRITERS
                && let Some(victim) = pick_lru_victim(
                    &mut self.session.writers_order,
                    &self.session.writers,
                    &self.landing.batch,
                    files,
                )
            {
                self.session.writers.remove(&victim);
            }
            let prev = self.session.writers.insert(file.clone(), agent.to_string());
            if prev.as_deref() != Some(agent) {
                dirty = true;
            }
            if touch_lru(&mut self.session.writers_order, file, !existed) {
                dirty = true;
            }
        }
        if dirty {
            self.session.seen_dirty = true;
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
    /// and clears its `seen`, `last_files`, `holds`, `deferred_notes`, and
    /// `subagent_steps`.
    fn clear_agent_data(&mut self, agent: &str, heir: &str) {
        let at = now();
        self.inbox.words.retain_mut(|w| {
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
        self.session.deferred_notes.retain(|n| n.agent != agent);
        self.landing.subagent_steps.remove(agent);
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

    /// Determine whether the actor of `event` owns this worktree's full turn-end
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
        let agent = super::word::agent_of(event);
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

    /// Transitional wrapper for Round 10's unmodified `turn.rs:281`
    /// (`locked.state.end_other_subagents(&actor)`): reads ONLY `session.agents`
    /// and delegates every removal to `forget_agent_to`.
    /// Deletion condition: remove once Round 10 updates `turn.rs` directly.
    pub fn end_other_subagents(&mut self, keep: &str) {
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
        self.end_other_subagents(MAIN);
    }

    /// Drop one-step-late windows and deferred notes when a turn or session ends.
    pub fn clear_due(&mut self) {
        self.session.deferred_notes.clear();
        for w in &mut self.inbox.words {
            w.due.clear();
            w.set_due_tree(None);
        }
    }

    /// The session ended: end all subagents, drop notes (nobody will read them),
    /// clear pending `due`/`due_tree` on remaining todos, and reset session scope.
    pub fn close_session(&mut self) {
        self.end_subagents();
        let at = now();
        self.inbox.words.retain_mut(|w| {
            if w.todo {
                w.due.clear();
                w.set_due_tree(None);
                true
            } else {
                drop_note(w, at)
            }
        });
        self.session.clear_on_end(at);
        self.landing.subagent_steps.clear();
        self.landing.has_before_model = false;
    }
}

#[cfg(test)]
mod tests {
    use super::super::word::{TELL, Word};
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
            Word::new(TELL, "t", true, vec!["x".into()], "do".into()),
            false,
        );
        s.put(
            Word::new(TELL, "n", false, vec!["x".into()], "fyi".into()),
            false,
        );

        s.end_agent("b", "a");
        assert_eq!(s.word(TELL, "t").unwrap().owner.as_deref(), Some("a"));
        assert!(s.word(TELL, "n").unwrap().done());
        assert_eq!(s.session.writers.get("x").map(String::as_str), Some("a"));
        assert!(s.session.agents.entry("b").unwrap().ended);
        assert!(!s.session.seen.contains_key("b"));
        assert!(s.session.seen.contains_key(MAIN));
        assert!(!s.session.last_files.contains_key("b"));
        assert!(s.session.last_files.contains_key(MAIN));
    }

    #[test]
    fn m10_seen_and_writers_evict_lru_not_alphabetically() {
        let mut s = DirState::fresh("/w");
        s.note_seen(MAIN, "h1", &["Cargo.toml".into()]);
        for i in 0..MAX_WRITERS {
            let p = format!("src/f{i:04}.rs");
            s.note_seen(MAIN, "h1", std::slice::from_ref(&p));
        }
        assert!(!s.session.seen[MAIN].contains_key("Cargo.toml"));
        s.note_seen(MAIN, "h1", &["Cargo.toml".into()]);
        s.note_seen(MAIN, "h1", &["zz/new.rs".into()]);
        assert!(s.session.seen[MAIN].contains_key("Cargo.toml"));

        s.wrote(MAIN, &["Cargo.toml".into()]);
        for i in 0..MAX_WRITERS {
            let p = format!("src/w{i:04}.rs");
            s.wrote(MAIN, std::slice::from_ref(&p));
        }
        assert!(!s.session.writers.contains_key("Cargo.toml"));
        s.wrote(MAIN, &["Cargo.toml".into()]);
        s.wrote(MAIN, &["zz/new.rs".into()]);
        assert!(s.session.writers.contains_key("Cargo.toml"));
    }

    #[test]
    fn m23_hears_matches_chain_including_cycles_and_unknown_parent() {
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
