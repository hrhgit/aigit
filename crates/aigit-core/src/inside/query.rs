//! First-parent history as logged by the caller.
use super::Inside;
use crate::git::Logged;

impl Inside {
    /// Walk `to`'s first-parent chain once, stopping if `stop` is reached.
    /// Returns `(hit_stop, commits)` in oldest-first order, or `None` when `to`
    /// is not a commit or any visited commit has NUL in its message or an
    /// `encoding` header (which git re-encodes or truncates).
    fn walk_first_parent(
        &self,
        stop: Option<gix::ObjectId>,
        to: &str,
    ) -> Option<(bool, Vec<Logged>)> {
        let mut at = self.commit(to)?;
        let mut commits = vec![];
        let mut buf = Vec::new();
        while Some(at) != stop {
            let sc = self.read_step_commit(at, &mut buf)?;
            let parent = sc
                .parents
                .first()
                .map(|p| gix::ObjectId::from_hex(p.as_bytes()))
                .transpose()
                .ok()?;
            commits.push(Logged {
                id: sc.id,
                parent: sc.parents.into_iter().next(),
                author: sc.author,
                message: sc.message,
            });
            match parent {
                Some(p) => at = p,
                None => break,
            }
        }
        let hit = stop.is_some() && Some(at) == stop;
        commits.reverse();
        Some((hit, commits))
    }

    /// The commits on the first-parent line after `from` (or from the very
    /// first one) up to `to`, oldest first. `None` when `from` is not on
    /// that line: what git lists then depends on more than this line.
    pub(crate) fn log_first_parent(&self, from: Option<&str>, to: &str) -> Option<Vec<Logged>> {
        let stop = match from {
            Some(from) => Some(self.commit(from)?),
            None => None,
        };
        let (hit, commits) = self.walk_first_parent(stop, to)?;
        if stop.is_some() && !hit {
            return None;
        }
        Some(commits)
    }
}
