//! Paths named by a tool. Shell arguments are hints only, never added to seen.
use super::note::{CORE, Note, recipient_of};
use super::receipt::Ticket;
use crate::contract::{HookEvent, Moment, Reply};
use crate::core::origin::{Origin, Told};
use crate::core::run::now;
use crate::core::state::DirState;
use crate::core::texts::Message;
use crate::core::{check_cmd, place::Place};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Default)]
struct Access {
    files: BTreeSet<String>,
    scopes: BTreeSet<String>,
}

impl Access {
    fn new(place: &Place, event: &HookEvent, touched: &[String]) -> Self {
        let mut access = Self::default();
        let Some(tool) = &event.tool else {
            return access;
        };
        if event.moment == Moment::BeforeTool {
            let paths = tool.writes.iter().flatten().chain(&tool.whole_file_writes);
            access
                .files
                .extend(paths.filter_map(|path| place.relative(path)));
            return access;
        }
        if tool.ok == Some(false) {
            return access;
        }
        access.files.extend(touched.iter().cloned());
        if tool.ok == Some(true) {
            for path in &tool.looks {
                if place.absolute(path).is_dir() {
                    access.scope(place, path);
                }
            }
        }
        if let Some(words) = tool.command.as_deref().and_then(check_cmd::simple_words) {
            access.command(place, &words);
        }
        access
    }

    fn scope(&mut self, place: &Place, path: &Path) {
        if let Some(relative) = place.relative(path) {
            self.scopes.insert(relative);
        } else if crate::core::place::same_dir(&place.absolute(path), &place.root) {
            self.scopes.insert(String::new());
        }
    }

    fn command(&mut self, place: &Place, words: &[String]) {
        let Some((program, args)) = words.split_first() else {
            return;
        };
        match program.as_str() {
            "git"
                if args
                    .first()
                    .is_some_and(|arg| matches!(arg.as_str(), "status" | "diff" | "ls-files")) =>
            {
                if let Some(split) = args.iter().position(|word| word == "--") {
                    for path in &args[split + 1..] {
                        self.scope(place, Path::new(path));
                    }
                } else if args[1..].iter().all(|arg| arg.starts_with('-')) {
                    self.scopes.insert(String::new());
                }
            }
            "ls" | "find" | "rg" | "cat" | "sed" | "head" | "tail" | "nl" | "grep" => {
                let listing = matches!(program.as_str(), "ls" | "find")
                    || (program == "rg" && args.iter().any(|a| a == "--files"));
                let mut paths = args.iter().filter(|word| !word.starts_with('-')).peekable();
                if listing && paths.peek().is_none() {
                    self.scope(place, Path::new("."));
                }
                for path in paths {
                    if listing || place.absolute(Path::new(path)).is_file() {
                        self.scope(place, Path::new(path));
                    }
                }
            }
            _ => {}
        }
    }

    fn matches(&self, path: &str, known: bool) -> bool {
        (!known && self.files.contains(path))
            || self
                .scopes
                .iter()
                .any(|scope| scope.is_empty() || Path::new(path).starts_with(scope))
    }
}

/// Create an addressed note only when the reader encounters the file. A
/// deferred note belongs to that reader even if a sibling calls back first.
pub(super) fn queue(state: &mut DirState, place: &Place, event: &HookEvent, touched: &[String]) {
    if state.session.origins.is_empty() || event.tool.is_none() {
        return;
    }
    let access = Access::new(place, event, touched);
    if access.files.is_empty() && access.scopes.is_empty() {
        return;
    }
    let recipient = recipient_of(event);
    let seen = state.session.seen.get(&state.session.actor(event));
    let mut existing: BTreeMap<&str, Vec<&Note>> = BTreeMap::new();
    for note in &state.inbox.notes {
        if let Some(id) = note.access.as_deref()
            && note.to.matches(recipient)
        {
            existing.entry(id).or_default().push(note);
        }
    }
    let mut notes = Vec::new();
    for group in &state.session.origins {
        if group.was_read_by(recipient) {
            continue;
        }
        let waiting = existing.get(group.id.as_str());
        let paths: Vec<_> = group
            .paths()
            .filter(|(path, always)| {
                if group.has_named(recipient, path) {
                    return false;
                }
                // A regular modification of an already seen file is handled by
                // caught-up. Explicit browsing never clears that protection.
                let known = !always && seen.is_some_and(|files| files.contains_key(*path));
                access.matches(path, known)
            })
            .map(|(path, _)| path.to_owned())
            .collect();
        let mut paths: Vec<String> = paths;
        if let Some(waiting) = waiting.filter(|_| !paths.is_empty()) {
            let named: BTreeSet<_> = waiting
                .iter()
                .flat_map(|note| group.named(&note.paths))
                .collect();
            paths.retain(|path| !named.contains(path));
        }
        let Some(first) = paths.first() else {
            continue;
        };
        let mut key = format!("access:{}:{recipient}", group.id);
        if waiting.is_some() {
            key = format!("{key}:{first}");
        }
        let text = group.describe(&paths);
        let mut note = Note::new(
            crate::core::delivery::note::RecipientSpec::one(recipient),
            CORE,
            &key,
            false,
            paths,
            text,
        );

        note.access = Some(group.id.clone());
        note.due = note.paths.clone();
        note.since = now();
        notes.push(note);
    }
    state.inbox.notes.extend(notes);
}

/// Retire superseded sources and update the text of queued notes. A reader
/// who already received a group stays done when only some paths are replaced.
pub(in crate::core) fn refresh(state: &mut DirState) {
    let groups: BTreeMap<_, _> = state
        .session
        .origins
        .iter()
        .map(|group| (group.id.as_str(), group))
        .collect();
    state.inbox.notes.retain_mut(|note| {
        let Some(id) = &note.access else { return true };
        let Some(group) = groups.get(id.as_str()) else {
            return false;
        };
        note.due.retain(|path| group.contains(path));
        if note.due.is_empty() {
            return false;
        }
        note.paths.clone_from(&note.due);
        note.text = group.describe(&note.paths);
        true
    });
}

/// Transfer completed source reads to the sidecar and remove their temporary
/// inbox notes. The next lookup of the same source stays silent.
pub(super) fn settle(state: &mut DirState) {
    let completed: Vec<_> = state
        .inbox
        .notes
        .iter()
        .enumerate()
        .filter(|(_, note)| note.access.is_some() && note.finished())
        .map(|(index, note)| {
            (
                index,
                note.access.clone().unwrap(),
                note.read_by.keys().cloned().collect::<Vec<_>>(),
                note.paths.clone(),
            )
        })
        .collect();
    for (index, id, readers, paths) in completed {
        if let Some(group) = state
            .session
            .origins
            .iter_mut()
            .find(|group| group.id == id)
        {
            for reader in readers {
                group.mark_told(&reader, &paths);
            }
            state.session.seen_dirty = true;
        }
        state.inbox.notes[index].access = None;
    }
}

/// Only supplement lines already accepted by Message::add. Resolve what the
/// commits were for, and titles for the rest, in one batch after the caller
/// has released the worktree lock.
#[derive(Default)]
pub(in crate::core) struct Context {
    pub(super) message: Message,
    pub(super) details: Vec<(usize, Origin)>,
    pub(super) told: Told,
}

impl Context {
    pub(in crate::core) fn is_empty(&self) -> bool {
        self.message.is_empty()
    }

    pub(in crate::core) fn reply(mut self, place: &Place, ticket: &Ticket) -> Reply {
        if self.message.is_empty() {
            return Reply::Nothing;
        }
        if !self.details.is_empty() {
            let mut told = self.told;
            told.ask(place, self.details.iter().map(|(_, group)| group));
            let titles = crate::core::sessions::titles(
                &place.root,
                self.details
                    .iter()
                    .filter(|(_, group)| !told.explains(group))
                    .filter_map(|(_, group)| group.agent.as_deref())
                    .collect(),
            );
            let lines: Vec<usize> = self.details.iter().map(|(line, _)| *line).collect();
            for (line, group) in self.details {
                let work = told.describe(&group);
                let mut details = group.details(place, work, &titles);
                // Several commits behind one note: say which one is meant.
                if !details.is_empty() && lines.iter().filter(|l| **l == line).count() > 1 {
                    details = format!("\n提交 {}：{details}", group.short());
                }
                if self.message.extend_note(line, &details) {
                    told.mark(&group);
                }
            }
            ticket.introduce(told);
        }
        Reply::Context {
            text: self.message.text(),
        }
    }
}
