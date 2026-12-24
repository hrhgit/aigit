//! The detectors operate only on normalized facts for one language family.
mod calls;
mod conditions;
mod fragments;

use crate::facts::Function;
pub use calls::{Caller, Links};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub type Lines = BTreeSet<(usize, usize)>;

#[derive(Default)]
pub struct Detail {
    pub changed: bool,
    pub spans: Lines,
    pub extra_spans: Lines,
    pub previous: Lines,
    pub extra: BTreeSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Diverged,
    Condition,
    Updates,
    Statements,
}

pub struct Finding {
    pub kind: Kind,
    pub weight: usize,
    pub shared: Vec<String>,
    pub sites: BTreeMap<usize, Detail>,
}

pub fn find(functions: &[Function], all: bool) -> Vec<Finding> {
    let mut out = Vec::new();
    conditions::compare(functions, all, &mut out);
    fragments::compare(functions, all, &mut out);
    out
}
