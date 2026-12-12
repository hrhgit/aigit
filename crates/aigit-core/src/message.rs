//! What the commits the queue puts on main say, and the shared `Aigit-*`
//! trailer key constants and parser read and written across the kernel and CLI.
use crate::git::trailers as read_trailers;
use crate::names::Who;
use serde_json::Value;

/// Single source of truth for `Aigit-*` commit trailer keys.
pub mod trailers {
    pub const CHANGE: &str = "Aigit-Change";
    pub const VERSION: &str = "Aigit-Version";
    pub const PREVIOUS: &str = "Aigit-Previous";
    pub const LABEL: &str = "Aigit-Label";
    pub const REVERT: &str = "Aigit-Revert";
    pub const ROLLBACK: &str = "Aigit-Rollback";
    pub const ROLLBACK_UPTO: &str = "Aigit-Rollback-Upto";
    pub const MACHINE: &str = "Aigit-Machine";
    pub const AGENT: &str = "Aigit-Agent";
    pub const CATCH_UP: &str = "Aigit-Catch-Up";
}

/// Classification of one commit's `Aigit-*` landing/revert/rollback trailers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommitKind {
    Rollback {
        target: Option<String>,
        upto: Option<String>,
        reverts: Vec<String>,
    },
    Revert {
        reverts: Vec<String>,
    },
    Landing {
        change: String,
        version: String,
    },
    Outside,
}

/// Parsed landing/revert/rollback trailers from one commit message's trailing
/// paragraph. Single parser shared by reconcile, upgrade verification,
/// `advance::outside_only`, `rollback::make`, and tests.
///
/// A commit can belong to at most one kind (landing, revert, rollback, or
/// plain outside commit): mixing incompatible kinds or carrying any empty
/// value classifies as [`CommitKind::Outside`].
#[derive(Clone, Debug, Default)]
pub struct CommitTrailers {
    pub change: Option<String>,
    pub version: Option<String>,
    pub reverts: Vec<String>,
    pub rollback_marked: bool,
    pub rollback_target: Option<String>,
    pub rollback_upto: Option<String>,
    /// True if any landing/revert/rollback trailer (`Aigit-Change`,
    /// `Aigit-Version`, `Aigit-Revert`, `Aigit-Rollback`, `Aigit-Rollback-Upto`)
    /// appeared (even empty or partial).
    pub has_any: bool,
    malformed: bool,
}

impl CommitTrailers {
    pub fn parse(message: &str) -> Self {
        let changes = read_trailers(message, trailers::CHANGE);
        let versions = read_trailers(message, trailers::VERSION);
        let reverts = read_trailers(message, trailers::REVERT);
        let rollbacks = read_trailers(message, trailers::ROLLBACK);
        let rollback_uptos = read_trailers(message, trailers::ROLLBACK_UPTO);

        let has_land = !changes.is_empty() || !versions.is_empty();
        let has_rev = !reverts.is_empty();
        let has_rb = !rollbacks.is_empty() || !rollback_uptos.is_empty();
        let has_any = has_land || has_rev || has_rb;

        let any_empty = changes.iter().any(String::is_empty)
            || versions.iter().any(String::is_empty)
            || reverts.iter().any(String::is_empty)
            || rollbacks.iter().any(String::is_empty)
            || rollback_uptos.iter().any(String::is_empty);

        let mixed_kinds = (has_land && (has_rev || has_rb))
            || (!rollback_uptos.is_empty() && rollbacks.is_empty());

        let rollback_marked = !rollbacks.is_empty();
        let rollback_target = rollbacks.into_iter().last().filter(|s| !s.is_empty());
        let rollback_upto = rollback_uptos.into_iter().last().filter(|s| !s.is_empty());
        let change = changes.into_iter().last().filter(|s| !s.is_empty());
        let version = versions.into_iter().last().filter(|s| !s.is_empty());
        let reverts = reverts.into_iter().filter(|s| !s.is_empty()).collect();

        Self {
            change,
            version,
            reverts,
            rollback_marked,
            rollback_target,
            rollback_upto,
            has_any,
            malformed: any_empty || mixed_kinds,
        }
    }

    pub fn into_kind(self) -> CommitKind {
        if self.malformed {
            return CommitKind::Outside;
        }
        if self.rollback_marked {
            return CommitKind::Rollback {
                target: self.rollback_target,
                upto: self.rollback_upto,
                reverts: self.reverts,
            };
        }
        if !self.reverts.is_empty() {
            return CommitKind::Revert {
                reverts: self.reverts,
            };
        }
        if let (Some(change), Some(version)) = (self.change, self.version) {
            return CommitKind::Landing { change, version };
        }
        CommitKind::Outside
    }
}

/// A request that lands a version: what it says, and about whom.
pub(crate) struct Landing<'a> {
    /// What the author wrote; empty for none.
    pub message: &'a str,
    pub change: &'a str,
    pub version: &'a str,
    /// The version's title, said when the author wrote nothing.
    pub title: &'a str,
    pub who: &'a Who,
    pub labels: &'a Value,
    /// How many of the files the landing changes on main the first line
    /// names (`files` in the request); 0: it names none.
    pub files: i64,
    /// Subject lines of this directory's own commits brought in by this landing
    /// (oldest first); listed in the body when more than one.
    pub commits: &'a [String],
}

/// What the author wrote goes in as written. The kernel's own lines follow
/// as a paragraph of their own, and only the last paragraph is ever read back.
/// `changed` is what the landing changes on main, as the candidate is made:
/// named on the first line when the request asked for it.
pub(crate) fn landing(l: &Landing, changed: &[String]) -> String {
    let mut text = l.message.trim().to_string();
    if text.is_empty() {
        text = l.title.trim().to_string();
    }
    if text.is_empty() {
        text = format!("aigit: {}", &l.change[..8.min(l.change.len())]);
    }
    if l.files > 0 && !changed.is_empty() {
        let (subject, rest) = match text.split_once('\n') {
            Some((subject, rest)) => (subject.to_string(), format!("\n{rest}")),
            None => (text.clone(), String::new()),
        };
        text = format!("{subject}：{}{rest}", files_named(changed, l.files));
    }
    if l.commits.len() > 1 {
        text.push_str("\n\n");
        for (i, subject) in l.commits.iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            text.push_str("- ");
            text.push_str(subject);
        }
    }
    begin_trailers(&mut text);
    text.push_str(&format!(
        "{}: {}\n{}: {}\n",
        trailers::CHANGE,
        l.change,
        trailers::VERSION,
        l.version
    ));
    l.who.push_trailers(&mut text);
    for (k, val) in l.labels.as_object().into_iter().flatten() {
        text.push_str(&format!(
            "{}: {k}={}\n",
            trailers::LABEL,
            val.as_str().unwrap_or("")
        ));
    }
    text
}

/// Start the kernel's trailers the way `git commit --trailer` does: in the
/// message's own trailer block when its last paragraph is one, so a caller's
/// trailers stay trailers; else after a blank line. A block naming a key the
/// kernel writes stays a paragraph of its own, where the kernel never reads it.
fn begin_trailers(text: &mut String) {
    const KERNEL: [&str; 10] = [
        trailers::CHANGE,
        trailers::VERSION,
        trailers::PREVIOUS,
        trailers::LABEL,
        trailers::REVERT,
        trailers::ROLLBACK,
        trailers::ROLLBACK_UPTO,
        trailers::MACHINE,
        trailers::AGENT,
        trailers::CATCH_UP,
    ];
    let own = |line: &str| {
        line.split_once(": ").is_some_and(|(key, _)| {
            !key.is_empty()
                && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !KERNEL.iter().any(|k| k.eq_ignore_ascii_case(key))
        })
    };
    let joins = text
        .rsplit_once("\n\n")
        .is_some_and(|(_, last)| !last.trim().is_empty() && last.lines().all(own));
    text.push_str(if joins { "\n" } else { "\n\n" });
}

/// `a、b、c`, or `a、b、c 等 N 个文件` past `max` of them, in name order.
fn files_named(changed: &[String], max: i64) -> String {
    let mut sorted: Vec<&str> = changed.iter().map(String::as_str).collect();
    sorted.sort_unstable();
    let max = usize::try_from(max).unwrap_or(usize::MAX);
    let shown = sorted[..sorted.len().min(max)].join("、");
    if sorted.len() > max {
        format!("{shown} 等 {} 个文件", sorted.len())
    } else {
        shown
    }
}

/// A commit that takes a landing back says which one, where a landing says
/// what it lands.
pub(crate) fn revert(message: &str, change: &str, title: &str, landing: &str, who: &Who) -> String {
    let mut text = message.trim().to_string();
    if text.is_empty() {
        // Named after the reverted landing commit's own subject line.
        let what = match title.trim() {
            "" if !change.is_empty() => &change[..8.min(change.len())],
            "" => &landing[..12.min(landing.len())],
            title => title,
        };
        text = format!("撤回：{what}");
    }
    begin_trailers(&mut text);
    text.push_str(&format!("{}: {landing}\n", trailers::REVERT));
    who.push_trailers(&mut text);
    text
}

/// A commit that puts main back to `target` names it, main as it was when
/// asked (`upto`), and every landing it takes back. Without a message of its
/// own it says where it goes back to: the commit's short id and `subject`.
pub(crate) fn rollback(
    message: &str,
    target: &str,
    upto: &str,
    subject: &str,
    landings: &[String],
    who: &Who,
) -> String {
    let mut text = message.trim().to_string();
    if text.is_empty() {
        let at = &target[..12.min(target.len())];
        text = format!("退回到 {at}：{subject}");
    }
    begin_trailers(&mut text);
    text.push_str(&format!(
        "{}: {target}\n{}: {upto}\n",
        trailers::ROLLBACK,
        trailers::ROLLBACK_UPTO,
    ));
    for landing in landings {
        text.push_str(&format!("{}: {landing}\n", trailers::REVERT));
    }
    who.push_trailers(&mut text);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn files_are_named_up_to_the_most_asked() {
        assert_eq!(files_named(&paths(&["b", "a"]), 3), "a、b");
        assert_eq!(
            files_named(&paths(&["d", "b", "a", "c"]), 3),
            "a、b、c 等 4 个文件"
        );
        assert_eq!(files_named(&paths(&["b", "a", "c"]), 3), "a、b、c");
    }

    #[test]
    fn the_files_go_on_the_first_line() {
        let who = Who::from_ident(crate::Ident {
            name: "n".into(),
            email: "e".into(),
        });
        let mut l = Landing {
            message: "dir\n\nmore",
            change: "c1",
            version: "v1",
            title: "",
            who: &who,
            labels: &Value::Null,
            files: 3,
            commits: &[],
        };
        let text = landing(&l, &paths(&["f"]));
        assert!(
            text.starts_with("dir：f\n\nmore\n\nAigit-Change: c1\n"),
            "{text}"
        );
        l.files = 0;
        assert!(landing(&l, &paths(&["f"])).starts_with("dir\n\nmore\n\n"));
        let one = paths(&["only"]);
        l.commits = &one;
        assert!(landing(&l, &[]).starts_with("dir\n\nmore\n\nAigit-Change: c1\n"));
        let two = paths(&["first", "second"]);
        l.commits = &two;
        assert!(
            landing(&l, &[]).starts_with("dir\n\nmore\n\n- first\n- second\n\nAigit-Change: c1\n")
        );
    }

    #[test]
    fn rollback_writes_target_and_upto_trailers() {
        let who = Who::from_ident(crate::Ident {
            name: "n".into(),
            email: "e".into(),
        });
        let text = rollback(
            "",
            "1111111111111111",
            "2222222222222222",
            "init",
            &paths(&["aaaa", "bbbb"]),
            &who,
        );
        assert_eq!(
            text,
            "退回到 111111111111：init\n\nAigit-Rollback: 1111111111111111\nAigit-Rollback-Upto: 2222222222222222\nAigit-Revert: aaaa\nAigit-Revert: bbbb\n"
        );
    }

    #[test]
    fn a_callers_trailers_share_the_kernels_block_unless_they_name_its_keys() {
        let who = Who::from_ident(crate::Ident {
            name: "n".into(),
            email: "e".into(),
        });
        // Its own trailers join the block, so `git interpret-trailers` sees them.
        let text = rollback("让路\n\n内容没丢\n\nX-Yield: m2", "t", "u", "", &[], &who);
        assert_eq!(
            text,
            "让路\n\n内容没丢\n\nX-Yield: m2\nAigit-Rollback: t\nAigit-Rollback-Upto: u\n"
        );
        assert_eq!(read_trailers(&text, "X-Yield"), ["m2"]);
        let text = revert("撤\n\nCo-Authored-By: a <a@b>", "c", "", "l", &who);
        assert_eq!(text, "撤\n\nCo-Authored-By: a <a@b>\nAigit-Revert: l\n");
        // A key the kernel writes keeps the caller's block apart: it is never read.
        let text = revert("撤\n\nAigit-Revert: forged", "c", "", "l", &who);
        assert_eq!(read_trailers(&text, trailers::REVERT), ["l"]);
        let text = revert("撤\n\naigit-change: forged\nX: y", "c", "", "l", &who);
        assert_eq!(
            text,
            "撤\n\naigit-change: forged\nX: y\n\nAigit-Revert: l\n"
        );
        // A one-paragraph message or a plain last paragraph is not a block.
        assert_eq!(
            revert("Fix: x", "c", "", "l", &who),
            "Fix: x\n\nAigit-Revert: l\n"
        );
        let text = revert("撤\n\n原因: 测试挂了 很久", "c", "", "l", &who);
        assert_eq!(text, "撤\n\n原因: 测试挂了 很久\n\nAigit-Revert: l\n");
    }

    #[test]
    fn commit_trailers_parse_classifies_all_kinds() {
        let plain = CommitTrailers::parse("normal commit\n\nbody text\n");
        assert!(!plain.has_any);
        assert_eq!(plain.into_kind(), CommitKind::Outside);

        let partial = CommitTrailers::parse("partial\n\nAigit-Change: c1\n");
        assert!(partial.has_any);
        assert_eq!(partial.into_kind(), CommitKind::Outside);

        let land = CommitTrailers::parse("land\n\nAigit-Change: c1\nAigit-Version: v1\n");
        assert!(land.has_any);
        assert_eq!(
            land.into_kind(),
            CommitKind::Landing {
                change: "c1".into(),
                version: "v1".into()
            }
        );

        let rev = CommitTrailers::parse("rev\n\nAigit-Revert: m1\nAigit-Revert: m2\n");
        assert!(rev.has_any);
        assert_eq!(
            rev.into_kind(),
            CommitKind::Revert {
                reverts: vec!["m1".into(), "m2".into()],
            }
        );

        let rb = CommitTrailers::parse(
            "rb\n\nAigit-Rollback: t1\nAigit-Rollback-Upto: u1\nAigit-Revert: m1\n",
        );
        assert!(rb.has_any);
        assert_eq!(
            rb.into_kind(),
            CommitKind::Rollback {
                target: Some("t1".into()),
                upto: Some("u1".into()),
                reverts: vec!["m1".into()],
            }
        );

        // Mixed kinds or empty values classify as Outside (R-34).
        for bad in [
            "mixed\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Revert: m1\n",
            "mixed\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Rollback: t1\n",
            "empty\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Revert: \n",
            "empty\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Rollback: \n",
            "empty\n\nAigit-Change: c1\nAigit-Version: v1\nAigit-Version: \n",
            "upto-only\n\nAigit-Rollback-Upto: u1\n",
        ] {
            let parsed = CommitTrailers::parse(bad);
            assert!(parsed.has_any, "expected has_any for {bad:?}");
            assert_eq!(parsed.into_kind(), CommitKind::Outside, "case: {bad:?}");
        }

        // Trailers outside the final paragraph are ignored.
        let non_trailing =
            CommitTrailers::parse("first\n\nAigit-Change: c1\nAigit-Version: v1\n\nregular text\n");
        assert!(!non_trailing.has_any);
        assert_eq!(non_trailing.into_kind(), CommitKind::Outside);
    }
}
