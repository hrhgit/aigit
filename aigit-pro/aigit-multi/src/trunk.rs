//! 主干这一步：计算本机主干与共有主干的关系、规划主干往后接推送；
//! 本机在后与分叉留给后续轮次（等内核新接口）。

use crate::refs;
use crate::remote::PushOp;
use crate::{Repo, Result};

/// 本机主干与共有主干的关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Same,
    Ahead,
    Behind,
    Diverged,
    None,
}

impl Relation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Same => "same",
            Self::Ahead => "ahead",
            Self::Behind => "behind",
            Self::Diverged => "diverged",
            Self::None => "none",
        }
    }
}

/// 算出本机主干和共有主干的关系。
pub fn relation(repo: &Repo, local_main: &str, shared_main: Option<&str>) -> Result<Relation> {
    let Some(shared) = shared_main else {
        return Ok(Relation::None);
    };
    if local_main == shared {
        return Ok(Relation::Same);
    }
    if repo.is_ancestor(shared, local_main)? {
        return Ok(Relation::Ahead);
    }
    if repo.is_ancestor(local_main, shared)? {
        return Ok(Relation::Behind);
    }
    Ok(Relation::Diverged)
}

/// 这一轮主干推送条目：只在 `None` 和 `Ahead` 时往后接（不强推）。
pub fn plan_push(local_main: &str, branch: &str, rel: Relation) -> Option<PushOp> {
    match rel {
        Relation::None | Relation::Ahead => Some(PushOp::FastForward {
            commit: local_main.to_string(),
            remote_ref: refs::remote_main_ref(branch),
        }),
        Relation::Same | Relation::Behind | Relation::Diverged => None,
    }
}
