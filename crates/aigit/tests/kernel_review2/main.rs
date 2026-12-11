//! Regression tests for the fixes of the second kernel review (复审二轮):
//! an entry is settled by the landing that is its own candidate when another
//! landing of the same version arrives with it (R-03); `enqueue` after a
//! reverted queue landing and an external re-landing answers with the
//! re-landing (R-04); an entry left without a candidate is settled by an
//! external landing without breaking the center (R-11); the git program is
//! found the same way inside and outside a git hook (R-06/R-25/R-26). The
//! upgrade fixes (R-01/R-13/R-17) are in `tests/upgrade/format2_review.rs`.
#[path = "../common/mod.rs"]
mod common;
mod git_program;
mod queue_settle;

use common::Lab;
use serde_json::Value;

/// The answer to a request that must succeed.
pub(crate) fn ask(lab: &Lab, req: Value) -> Value {
    let r = lab.request(req.clone());
    assert_eq!(r.code, 0, "{req}: {} {}", r.out, r.err);
    r.json
}

/// The tree of `commit`.
pub(crate) fn tree_of(lab: &Lab, commit: &str) -> String {
    lab.git(&lab.repo(), &["rev-parse", &format!("{commit}^{{tree}}")])
}

/// A commit of `tree` on `parents` saying `msg`.
pub(crate) fn commit_tree(lab: &Lab, tree: &str, parents: &[&str], msg: &str) -> String {
    let mut args = vec!["commit-tree", tree];
    for p in parents {
        args.extend(["-p", p]);
    }
    args.extend(["-m", msg]);
    lab.git(&lab.repo(), &args)
}

/// The message of a landing of `(change, version)` made outside the queue.
pub(crate) fn landing_msg(subject: &str, change: &str, version: &str) -> String {
    format!("{subject}\n\nAigit-Change: {change}\nAigit-Version: {version}\n")
}
