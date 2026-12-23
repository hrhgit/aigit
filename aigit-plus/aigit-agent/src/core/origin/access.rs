//! Paths named by a tool. Shell arguments are hints only, never added to seen.
use crate::contract::Tool;
use crate::core::{check_cmd, place::Place};
use std::collections::BTreeSet;
use std::path::Path;

#[derive(Default)]
pub(super) struct Access {
    files: BTreeSet<String>,
    scopes: BTreeSet<String>,
}

impl Access {
    pub(super) fn new(place: &Place, tool: &Tool, changed: &[String]) -> Self {
        let mut access = Self::default();
        if tool.ok == Some(false) {
            return access;
        }
        access.files.extend(changed.iter().cloned());
        if tool.ok == Some(true) {
            for path in tool
                .reads
                .iter()
                .chain(tool.read_ranges.iter().map(|r| &r.path))
            {
                if let Some(path) = place.relative(path) {
                    access.files.insert(path);
                }
            }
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

    pub(super) fn matches(&self, path: &str, known: bool) -> bool {
        (!known && self.files.contains(path))
            || self
                .scopes
                .iter()
                .any(|scope| scope.is_empty() || Path::new(path).starts_with(scope))
    }
}
