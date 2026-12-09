//! Agent lineage, per-agent `seen`/`last_files`/`writers` tracking, word
//! ownership resolution, and agent/session lifecycle transitions (S-13, M-19).

use super::hold;
use super::run::now;
use super::state::DirState;
use super::word::{MAIN, drop_note};
use crate::contract::HookEvent;

/// Role of the actor finishing a turn in this worktree (7.2.3, S-05).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActorRole {
    /// Owns this worktree's full turn-end lifecycle (main agent or sole standalone subagent).
    Lead { id: String, is_subagent: bool },
    /// Subagent sharing this worktree with a live main session, a superior, or
    /// another active sibling subagent: manages only its own holds and todos.
    Helper(String),
}

/// The most files whose writers (or per-agent seen entries) are remembered.
const MAX_WRITERS: usize = 4096;
/// The most subagent lineage entries remembered in one session (M-10).
const MAX_AGENTS: usize = 512;

/// Pick the oldest eviction victim from `order` (LRU) skipping protected paths,
/// falling back to the first non-protected key in `map` if `order` was incomplete.
fn pick_lru_victim(
    order: &mut Vec<String>,
    map: &std::collections::BTreeMap<String, String>,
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
    /// A subagent seen: remember its superior when the host tells it.
    pub fn learn(&mut self, event: &HookEvent) {
        let Some(sub) = &event.subagent else {
            return;
        };
        let Some(id) = &sub.id else {
            return;
        };
        self.learn_parent(id, sub.parent.as_deref(), sub.parent_is_root);
    }

    /// Remember `id`'s direct superior (`parent`, or root main agent when
    /// `parent_is_root` is true). Shared by eager `learn` and lazy
    /// `Host::resolve_lineage` (L-11).
    pub fn learn_parent(&mut self, id: &str, parent: Option<&str>, parent_is_root: bool) {
        let parent = match (parent, parent_is_root) {
            (_, true) => MAIN.to_string(),
            (Some(parent), false) if parent != id => parent.to_string(),
            _ => return,
        };
        if !self.session.agents.contains_key(id) && self.session.agents.len() >= MAX_AGENTS {
            let victim = self
                .session
                .agents
                .keys()
                .find(|k| {
                    !self
                        .inbox
                        .words
                        .iter()
                        .any(|w| w.owner.as_deref() == Some(k.as_str()))
                        && !self.session.writers.values().any(|w| w == *k)
                })
                .or_else(|| self.session.agents.keys().next())
                .cloned();
            if let Some(v) = victim {
                self.session.agents.remove(&v);
            }
        }
        self.session.agents.insert(id.to_string(), parent);
    }

    /// Record that `agent` read or wrote `files` while `HEAD` was `head`, so
    /// later catch-ups know which files were already in that agent's context.
    /// Evicts by LRU order (`seen_order`) rather than alphabetically (M-10).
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
                let head_changed = prev != head;
                if head_changed {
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
    /// entry when the call changed nothing) for one-step-late delivery (M-19).
    pub fn set_last_files(&mut self, agent: &str, files: Vec<String>) {
        if files.is_empty() {
            self.session.last_files.remove(agent);
        } else {
            self.session.last_files.insert(agent.to_string(), files);
        }
    }

    /// `agent` changed `files`. Evicts by LRU order (`writers_order`, M-10).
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
            at = self.session.agents.get(at).map_or(MAIN, String::as_str);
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
    /// below it, and words nobody owns yet. Zero-allocation walk matching `chain` (M-23).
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
            at = self.session.agents.get(at).map_or(MAIN, String::as_str);
            if at == agent {
                return true;
            }
        }
        false
    }

    /// A subagent is over. Its todos go to `heir` (its superior), its notes
    /// (including its own `caught-up:<agent>`) and per-agent `seen`/`last_files`
    /// are dropped, and the files it changed count as the heir's.
    pub fn end_agent(&mut self, agent: &str, heir: &str) {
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
        self.session.agents.remove(agent);
        let removed_seen = self.session.seen.remove(agent).is_some();
        let removed_order = self.session.seen_order.remove(agent).is_some();
        if writers_changed || removed_seen || removed_order {
            self.session.seen_dirty = true;
        }
        self.session.last_files.remove(agent);
        self.session.deferred_notes.retain(|n| n.agent != agent);
        self.landing.subagent_steps.remove(agent);
        for parent in self.session.agents.values_mut() {
            if parent == agent {
                *parent = heir.to_string();
            }
        }
    }

    /// Determine whether the actor of `event` owns this worktree's full turn-end
    /// lifecycle (`Lead`) or shares it with a live main session, superior, or
    /// sibling subagent (`Helper`) (S-05, S-06).
    pub fn actor_role(&self, event: &HookEvent, at: u64) -> ActorRole {
        if event.subagent.is_none() {
            return ActorRole::Lead {
                id: MAIN.to_string(),
                is_subagent: false,
            };
        }
        let agent = super::word::agent_of(event);
        if self.is_sole_standalone_subagent(&agent, at) {
            ActorRole::Lead {
                id: agent,
                is_subagent: true,
            }
        } else {
            ActorRole::Helper(agent)
        }
    }

    /// Whether `agent` is the sole standalone subagent owning this worktree:
    /// no live main session, no active non-main superior, and no other active
    /// sibling subagent (including holds, writers, seen, last_files, words, or
    /// registered agents) (S-05, S-06).
    pub fn is_sole_standalone_subagent(&self, agent: &str, at: u64) -> bool {
        if self.session.id.is_some() && self.session.ended.is_none() {
            return false;
        }
        let has_active_superior = self.chain(agent).into_iter().any(|sup| {
            sup != agent
                && sup != MAIN
                && (hold::has_active_hold_for(self, &sup, at)
                    || self.session.seen.contains_key(&sup)
                    || self.session.last_files.contains_key(&sup)
                    || self.session.writers.values().any(|w| w == &sup)
                    || self
                        .inbox
                        .words
                        .iter()
                        .any(|w| w.owner.as_deref() == Some(sup.as_str())))
        });
        if has_active_superior {
            return false;
        }
        // Any other active non-descendant subagent (e.g. sibling swarm worker)
        // means this worktree is shared; do not clear its holds or land its WIP (S-05(3)).
        let has_active_sibling = self
            .active_subagents(at)
            .into_iter()
            .any(|other| other != agent && !self.hears(agent, Some(&other)));
        !has_active_sibling
    }

    fn active_subagents(&self, at: u64) -> Vec<String> {
        let mut subs: Vec<String> = self
            .session
            .holds
            .iter()
            .filter(|h| h.active_until > at)
            .map(|h| h.agent.clone())
            .chain(self.session.agents.keys().cloned())
            .chain(self.session.seen.keys().cloned())
            .chain(self.session.last_files.keys().cloned())
            .chain(self.session.writers.values().cloned())
            .chain(self.landing.subagent_steps.keys().cloned())
            .chain(self.inbox.words.iter().filter_map(|w| w.owner.clone()))
            .filter(|a| a != MAIN)
            .collect();
        subs.sort();
        subs.dedup();
        subs
    }

    /// End every subagent other than `keep`, handing their todos to `keep`.
    pub fn end_other_subagents(&mut self, keep: &str) {
        let mut subs: Vec<String> = self
            .inbox
            .words
            .iter()
            .filter_map(|w| w.owner.clone())
            .chain(self.session.writers.values().cloned())
            .chain(self.session.agents.keys().cloned())
            .chain(self.session.seen.keys().cloned())
            .chain(self.session.last_files.keys().cloned())
            .chain(self.session.deferred_notes.iter().map(|n| n.agent.clone()))
            .chain(self.landing.subagent_steps.keys().cloned())
            .chain(self.session.holds.iter().map(|h| h.agent.clone()))
            .filter(|a| a != MAIN && a != keep)
            .collect();
        subs.sort();
        subs.dedup();
        for sub in subs {
            self.end_agent(&sub, keep);
        }
    }

    /// Every subagent is over: all of them hand over to the main agent.
    pub fn end_subagents(&mut self) {
        self.end_other_subagents(MAIN);
    }

    /// The session is over: notes are dropped, nobody will read them; todos
    /// stay for the next session, as the main agent's.
    pub fn close_session(&mut self) {
        let at = now();
        self.end_subagents();
        self.inbox.words.retain_mut(|w| w.todo || drop_note(w, at));
        self.clear_due();
        self.session.clear_on_end(at);
    }

    /// Clear any leftover `due` / `due_tree` marks across all words and any
    /// deferred one-shot notes (used when a turn or session finishes so old
    /// turn-step triggers do not leak).
    pub fn clear_due(&mut self) {
        for w in &mut self.inbox.words {
            w.due.clear();
            w.set_due_tree(None);
        }
        self.session.deferred_notes.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::word::{CORE, TELL, Word};

    fn state() -> DirState {
        let mut s = DirState::fresh("/w");
        s.session.agents.insert("a".into(), MAIN.into());
        s.session.agents.insert("b".into(), "a".into());
        s.session.agents.insert("c".into(), "a".into());
        s
    }

    #[test]
    fn owners_and_who_hears() {
        let mut s = state();
        s.wrote("b", &["x".into()]);
        s.wrote("c", &["y".into()]);
        assert_eq!(s.owner_of(&["x".into()]).as_deref(), Some("b"));
        assert_eq!(s.owner_of(&["x".into(), "y".into()]).as_deref(), Some("a"));
        assert_eq!(s.owner_of(&["z".into()]), None);
        assert!(s.hears("b", Some("b")));
        assert!(s.hears("a", Some("b")));
        assert!(s.hears(MAIN, Some("b")));
        assert!(!s.hears("c", Some("b")));
        assert!(!s.hears("b", Some(MAIN)));
        // Superior unknown: only the main agent is above it.
        assert_eq!(s.chain("u"), vec!["u".to_string(), MAIN.to_string()]);
    }

    #[test]
    fn a_subagent_ending_hands_todos_up_and_drops_notes() {
        let mut s = state();
        s.wrote("b", &["x".into()]);
        s.note_seen("b", "h1", &["x".into()]);
        s.note_seen(MAIN, "h1", &["m".into()]);
        s.set_last_files("b", vec!["x".into()]);
        s.set_last_files(MAIN, vec!["m".into()]);
        s.put(
            Word::new(CORE, "t", true, vec!["x".into()], "do".into()),
            false,
        );
        s.put(
            Word::new(CORE, "n", false, vec!["x".into()], "see".into()),
            false,
        );
        s.put(
            Word::new(TELL, "m", false, vec!["x".into()], "see".into()),
            false,
        );
        s.end_agent("b", "a");
        assert_eq!(s.word(CORE, "t").unwrap().owner.as_deref(), Some("a"));
        assert!(s.word(CORE, "n").is_none());
        assert!(s.word(TELL, "m").unwrap().done());
        assert_eq!(s.session.writers["x"], "a");
        assert!(!s.session.seen.contains_key("b"));
        assert!(s.session.seen.contains_key(MAIN));
        assert!(!s.session.last_files.contains_key("b"));
        assert_eq!(s.session.last_files[MAIN], vec!["m".to_string()]);
    }

    #[test]
    fn m10_seen_and_writers_evict_lru_not_alphabetically() {
        let mut s = DirState::fresh("/w");
        // Insert Cargo.toml early, fill up to MAX_WRITERS with z-prefixed cold files,
        // then re-touch Cargo.toml so it becomes newest before overflowing by 1.
        s.note_seen(MAIN, "h1", &["Cargo.toml".into()]);
        s.wrote(MAIN, &["Cargo.toml".into()]);
        for i in 0..(MAX_WRITERS - 1) {
            let p = format!("z/file_{i:04}.rs");
            s.note_seen(MAIN, "h1", std::slice::from_ref(&p));
            s.wrote(MAIN, std::slice::from_ref(&p));
        }
        // Re-touch Cargo.toml (currently at index 0, older half) -> moves to newest.
        s.note_seen(MAIN, "h1", &["Cargo.toml".into()]);
        s.wrote(MAIN, &["Cargo.toml".into()]);
        // Overflow by 1: z/file_0000.rs (oldest) must be evicted, NOT Cargo.toml!
        s.note_seen(MAIN, "h1", &["zz/new.rs".into()]);
        s.wrote(MAIN, &["zz/new.rs".into()]);

        let seen = &s.session.seen[MAIN];
        assert_eq!(seen.len(), MAX_WRITERS);
        assert!(
            seen.contains_key("Cargo.toml"),
            "hot Cargo.toml must survive LRU eviction"
        );
        assert!(
            !seen.contains_key("z/file_0000.rs"),
            "oldest cold entry must be evicted"
        );
        assert_eq!(s.session.writers.len(), MAX_WRITERS);
        assert!(s.session.writers.contains_key("Cargo.toml"));
        assert!(!s.session.writers.contains_key("z/file_0000.rs"));
    }

    #[test]
    fn m23_hears_matches_chain_including_cycles_and_unknown_parent() {
        let mut s = state();
        s.session.agents.insert("cyc1".into(), "cyc2".into());
        s.session.agents.insert("cyc2".into(), "cyc1".into());
        for owner in [MAIN, "a", "b", "c", "u", "cyc1", "cyc2"] {
            let chain = s.chain(owner);
            for caller in [MAIN, "a", "b", "c", "u", "cyc1", "cyc2"] {
                assert_eq!(
                    s.hears(caller, Some(owner)),
                    caller == owner || chain.iter().any(|x| x == caller),
                    "mismatch for caller={caller:?} owner={owner:?}"
                );
            }
        }
    }
}
