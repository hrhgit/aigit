//! Per-agent file context (`seen`, `writers`) with bounded LRU eviction.

use super::state::DirState;
use std::collections::BTreeMap;

/// The most files whose writers (or per-agent seen entries) are remembered.
const MAX_WRITERS: usize = 4096;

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
    pub(super) fn seen_at_other_head<'a>(
        &self,
        agent: &str,
        head: &str,
        paths: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self.session.seen.get(agent).is_some_and(|seen| {
            paths
                .into_iter()
                .any(|path| seen.get(path).is_some_and(|old| old != head))
        })
    }

    /// Record that `agent` read or wrote `files` while `HEAD` was `head`, so
    /// later catch-ups know which files were already in that agent's context.
    /// Evicts by LRU order (`seen_order`).
    pub fn note_seen(&mut self, agent: &str, head: &str, files: &[String]) {
        if head.is_empty() || files.is_empty() {
            return;
        }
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
                && let Some(victim) = pick_lru_victim(order, seen, &[], files)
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

    // A diff can show a changed path but cannot prove which overlapping tool
    // wrote it. Invalidate stale attribution without disturbing who history.
    pub(super) fn forget_writers(&mut self, paths: &[String]) {
        let session = &mut self.session;
        let before = session.writers.len() + session.during.len();
        for path in paths {
            session.writers.remove(path);
            session.during.remove(path);
        }
        if session.writers.len() + session.during.len() != before {
            session
                .writers_order
                .retain(|p| session.writers.contains_key(p));
            session.seen_dirty = true;
        }
    }

    /// `files` changed while a command of `agent` ran.
    pub(super) fn changed_during(&mut self, agent: &str, files: &[String]) {
        self.forget_writers(files);
        for file in files {
            if self.session.during.len() >= MAX_WRITERS {
                self.session.during.pop_first();
            }
            self.session.during.insert(file.clone(), agent.to_owned());
            self.session.seen_dirty = true;
        }
    }

    /// `agent` changed `files`. Evicts by LRU order (`writers_order`).
    pub fn wrote(&mut self, agent: &str, files: &[String]) {
        let mut dirty = false;
        for file in files {
            dirty |= self.session.during.remove(file).is_some();
            let existed = self.session.writers.contains_key(file);
            if !existed
                && self.session.writers.len() >= MAX_WRITERS
                && let Some(victim) = pick_lru_victim(
                    &mut self.session.writers_order,
                    &self.session.writers,
                    &[],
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
}

#[cfg(test)]
mod tests {
    use super::super::delivery::note::MAIN;
    use super::*;

    #[test]
    fn a_file_changed_by_a_command_is_told_to_whoever_ran_it() {
        let mut s = DirState::fresh("/w");
        s.register_agent("a", None, true, false, 1);
        s.register_agent("b", None, true, false, 2);
        s.session.id = Some("owner".into());
        let file = ["x".to_string()];
        s.wrote("a", &file);
        s.changed_during("b", &file);
        assert!(s.writers_for(&file).is_empty(), "no claim about the writer");
        assert!(s.responsible(&file).matches("b"));
        s.wrote("a", &file);
        assert!(s.responsible(&file).matches("a") && s.session.during.is_empty());
        assert!(s.responsible(&["y".into()]).matches("owner"));
    }

    #[test]
    fn seen_and_writers_evict_lru_not_alphabetically() {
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
}
