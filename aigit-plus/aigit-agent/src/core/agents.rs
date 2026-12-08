//! Agent lineage, per-agent `seen`/`last_files`/`writers` tracking, word
//! ownership resolution, and agent/session lifecycle transitions (S-13, M-19).

use super::run::now;
use super::state::DirState;
use super::word::{MAIN, drop_note};
use crate::contract::HookEvent;

/// The most files whose writers (or per-agent seen entries) are remembered.
const MAX_WRITERS: usize = 4096;

impl DirState {
    /// A subagent seen: remember its superior when the host tells it.
    pub fn learn(&mut self, event: &HookEvent) {
        let Some(sub) = &event.subagent else {
            return;
        };
        let Some(id) = &sub.id else {
            return;
        };
        let parent = match (&sub.parent, sub.parent_is_root) {
            (_, true) => MAIN.to_string(),
            (Some(parent), false) if parent != id => parent.clone(),
            _ => return,
        };
        self.session.agents.insert(id.clone(), parent);
    }

    /// Record that `agent` read or wrote `files` while `HEAD` was `head`, so
    /// later catch-ups know which files were already in that agent's context.
    pub fn note_seen(&mut self, agent: &str, head: &str, files: &[String]) {
        if head.is_empty() || files.is_empty() {
            return;
        }
        let batch = &self.landing.batch;
        let seen = self.session.seen.entry(agent.to_string()).or_default();
        for file in files {
            if !seen.contains_key(file) && seen.len() >= MAX_WRITERS {
                let victim = seen
                    .keys()
                    .find(|k| !batch.contains(k) && !files.contains(k))
                    .or_else(|| seen.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    seen.remove(&victim);
                }
            }
            seen.insert(file.clone(), head.to_string());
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

    /// `agent` changed `files`.
    pub fn wrote(&mut self, agent: &str, files: &[String]) {
        for file in files {
            if !self.session.writers.contains_key(file) && self.session.writers.len() >= MAX_WRITERS
            {
                let victim = self
                    .session
                    .writers
                    .keys()
                    .find(|k| !self.landing.batch.contains(k) && !files.contains(k))
                    .or_else(|| self.session.writers.keys().next())
                    .cloned();
                if let Some(victim) = victim {
                    self.session.writers.remove(&victim);
                }
            }
            self.session.writers.insert(file.clone(), agent.to_string());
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
    /// below it, and words nobody owns yet.
    pub fn hears(&self, agent: &str, owner: Option<&str>) -> bool {
        match owner {
            None => true,
            Some(owner) => owner == agent || self.chain(owner).iter().any(|a| a == agent),
        }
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
        for writer in self.session.writers.values_mut() {
            if writer == agent {
                *writer = heir.to_string();
            }
        }
        self.session.agents.remove(agent);
        self.session.seen.remove(agent);
        self.session.last_files.remove(agent);
        self.session.deferred_notes.retain(|n| n.agent != agent);
        self.landing.subagent_steps.remove(agent);
        for parent in self.session.agents.values_mut() {
            if parent == agent {
                *parent = heir.to_string();
            }
        }
    }

    /// Whether `agent` is a standalone subagent owning this worktree: no live
    /// main session and no non-main superior has recorded activity here (S-06).
    pub fn is_standalone_subagent(&self, agent: &str) -> bool {
        if self.session.id.is_some() && self.session.ended.is_none() {
            return false;
        }
        !self.chain(agent).into_iter().any(|sup| {
            sup != agent
                && sup != MAIN
                && (self.session.seen.contains_key(&sup)
                    || self.session.last_files.contains_key(&sup)
                    || self.session.writers.values().any(|w| w == &sup)
                    || self
                        .inbox
                        .words
                        .iter()
                        .any(|w| w.owner.as_deref() == Some(sup.as_str())))
        })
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
}
