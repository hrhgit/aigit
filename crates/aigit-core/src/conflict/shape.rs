//! One open change against main, for a conflict refresh: what it changed,
//! and how it goes onto main. Merges are not made here; they are asked
//! for all changes at once (`Round`).
use super::filter::{DirsIn, Footprint, MainDiff, attr_dir};
use crate::error::Result;
use crate::git::{DiffEntry, DiffKind, Merge, MergeAsk, MergePolicy};
use crate::merges::{MergeBatch, effective_base};
use crate::publish::VersionSnap;
use crate::store::Store;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) enum Onto {
    /// Not merged yet: the merge onto main is to be asked.
    Pending,
    /// Proven clean onto main from paths alone (`MainDiff::is_independent`);
    /// the merged tree is made only if someone needs it.
    Lazy,
    Merged(Merge),
    /// The merge failed; no advice for this change.
    Failed,
}

pub(super) struct Shape {
    pub(super) latest: VersionSnap,
    pub(super) base_tree: String,
    pub(super) diff: Arc<[DiffEntry]>,
    /// `diff(main_tree, onto.tree)` when that is not `diff` (the change
    /// met main, a cross-baseline rename `foo -> bar`, say).
    pub(super) onto_diff: Option<Arc<[DiffEntry]>>,
    pub(super) onto: Onto,
    /// `diff(main_tree, onto) == diff`: it did not meet main at all.
    pub(super) independent: bool,
    pub(super) exposed: bool,
    pub(super) has_add: bool,
    pub(super) has_del: bool,
    /// The change (or it put onto main) changes a `.gitattributes`.
    pub(super) touches_attrs: bool,
    /// Main changed no `.gitattributes` since the base.
    pub(super) base_attrs_as_main: bool,
}

fn touches(diff: &[DiffEntry]) -> bool {
    diff.iter().any(|e| attr_dir(&e.path).is_some())
}

impl Onto {
    pub(super) fn is_clean(&self) -> bool {
        match self {
            Onto::Lazy => true,
            Onto::Merged(m) => m.clean(),
            Onto::Pending | Onto::Failed => false,
        }
    }
}

/// What one refresh shares: main, the policy, and main's diffs by base.
pub(super) struct Context<'a> {
    pub(super) store: &'a Store,
    pub(super) main_tree: &'a str,
    pub(super) policy: Arc<MergePolicy>,
    main_diffs: HashMap<String, Option<MainDiff>>,
}

impl<'a> Context<'a> {
    pub(super) fn new(store: &'a Store, main_tree: &'a str, policy: Arc<MergePolicy>) -> Self {
        Context {
            store,
            main_tree,
            policy,
            main_diffs: HashMap::new(),
        }
    }

    /// `diff(base_tree, main_tree)`, by base. Names that are not UTF-8 are
    /// read with replacement characters (`Git::diff_lossy`): the change's
    /// own names are UTF-8, so it only sees more overlaps than there are.
    /// `None`: not readable at all; the change is merged with main.
    pub(super) fn main_diff(&mut self, base_tree: &str) -> Option<&MainDiff> {
        if !self.main_diffs.contains_key(base_tree) {
            let store = self.store;
            let entries = match store.diff(base_tree, self.main_tree) {
                Ok(entries) => Some(entries.to_vec()),
                Err(_) => store.git.diff_lossy(base_tree, self.main_tree).ok(),
            };
            let main_tree = self.main_tree.to_string();
            let in_main = |dirs: &[&str]| store.git.dirs_present_inside(&main_tree, dirs);
            let in_base = |dirs: &[&str]| store.git.dirs_present_inside(base_tree, dirs);
            let (in_main, in_base): (DirsIn<'_>, DirsIn<'_>) = (&in_main, &in_base);
            let made = entries.map(|e| MainDiff::new(&e, in_main, in_base));
            self.main_diffs.insert(base_tree.to_string(), made);
        }
        self.main_diffs.get(base_tree)?.as_ref()
    }

    /// What can be known of a change before merging anything. `None`: its
    /// version cannot be read; it gets no advice, and takes nobody else's.
    pub(super) fn shape(&mut self, latest: VersionSnap) -> Option<Shape> {
        let store = self.store;
        let base_tree =
            effective_base(store, &latest.change, Some(latest.seq), &latest.base).ok()?;
        let diff = store.diff(&base_tree, &latest.tree).ok()?;
        let has_add = diff.iter().any(|e| e.kind == DiffKind::Added);
        let has_del = diff.iter().any(|e| e.kind == DiffKind::Deleted);
        let touches_attrs = touches(&diff);
        let mut shape = Shape {
            latest,
            base_tree,
            diff,
            onto_diff: None,
            onto: Onto::Pending,
            independent: false,
            exposed: false,
            has_add,
            has_del,
            touches_attrs,
            base_attrs_as_main: true,
        };
        if shape.base_tree == self.main_tree {
            shape.onto = Onto::Merged(Merge {
                tree: shape.latest.tree.clone(),
                conflicts: vec![],
            });
            shape.independent = true;
            return Some(shape);
        }
        let clear = self.policy.clear;
        let Some(main_diff) = self.main_diff(&shape.base_tree) else {
            shape.exposed = true;
            shape.base_attrs_as_main = false;
            return Some(shape);
        };
        shape.base_attrs_as_main = !main_diff.touches_attrs();
        if clear && main_diff.is_independent(&shape.diff) {
            shape.onto = Onto::Lazy;
            shape.independent = true;
        } else {
            shape.exposed = main_diff.exposes(&shape.diff);
        }
        Some(shape)
    }

    /// The merge onto main, for a shape that needs it now.
    pub(super) fn onto_ask(&self, s: &Shape) -> MergeAsk {
        MergeAsk::new(&s.base_tree, &s.latest.tree, self.main_tree)
    }

    /// Merge onto main every shape in `want` that is `Pending` (and `Lazy`
    /// ones too when `lazy`), in one round.
    pub(super) fn settle(
        &mut self,
        shapes: &mut [Shape],
        want: &[usize],
        lazy: bool,
        batch: &mut MergeBatch,
    ) -> Result<()> {
        let pick: Vec<usize> = want
            .iter()
            .copied()
            .filter(|&i| match shapes[i].onto {
                Onto::Pending => true,
                Onto::Lazy => lazy,
                _ => false,
            })
            .collect();
        if pick.is_empty() {
            return Ok(());
        }
        let asks: Vec<MergeAsk> = pick.iter().map(|&i| self.onto_ask(&shapes[i])).collect();
        let answers = self.store.merge_batched(&asks, batch);
        for (i, answer) in pick.into_iter().zip(answers) {
            let s = &mut shapes[i];
            let was_lazy = matches!(s.onto, Onto::Lazy);
            s.onto = match answer {
                Ok(m) => Onto::Merged(m),
                Err(_) => Onto::Failed,
            };
            if !was_lazy {
                self.after_merge(s);
            }
        }
        self.store.write(|db| batch.flush(db))
    }

    /// A shape just merged onto main: what it changed there.
    fn after_merge(&self, s: &mut Shape) {
        let Onto::Merged(m) = &s.onto else { return };
        if !m.clean() {
            return;
        }
        let store = self.store;
        let found = match store.diff(self.main_tree, &m.tree) {
            Ok(d) => Some(d),
            Err(_) => store
                .git
                .diff_lossy(self.main_tree, &m.tree)
                .ok()
                .map(Arc::from),
        };
        match found {
            Some(d) => {
                s.touches_attrs |= touches(&d);
                s.onto_diff = Some(d);
            }
            // Not known what it changed on main: checked against everyone.
            None => s.exposed = true,
        }
    }

    /// The tree a change leaves main as, and the tree with the same
    /// `.gitattributes` to merge by: main itself where nothing changed them.
    pub(super) fn onto_tree(&self, s: &Shape) -> Option<(String, String)> {
        let Onto::Merged(m) = &s.onto else {
            return None;
        };
        if !m.clean() {
            return None;
        }
        let changed = s.onto_diff.as_deref().unwrap_or(&s.diff);
        let attrs = if touches(changed) {
            m.tree.clone()
        } else {
            self.main_tree.to_string()
        };
        Some((m.tree.clone(), attrs))
    }
}

impl Shape {
    pub(super) fn footprint(&self) -> Footprint<'_> {
        Footprint {
            diffs: [&self.diff, self.onto_diff.as_deref().unwrap_or(&[])],
            exposed: self.exposed,
            eligible: self.onto.is_clean(),
        }
    }
}
