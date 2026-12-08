//! File kind classification (code / test / doc) and "new place" detection
//! for Signal 4 landing.

/// What a file is, for telling when the agent moves on to a new place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Code,
    Test,
    Doc,
}

/// The kind of a work-directory-relative path.
pub fn kind(rel: &str) -> Kind {
    let lower = rel.to_ascii_lowercase();
    let parts: Vec<&str> = lower.split('/').collect();
    let (dirs, name) = parts.split_at(parts.len().saturating_sub(1));
    let name = name.first().copied().unwrap_or("");
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    let test_dir = |d: &&str| matches!(*d, "test" | "tests" | "__tests__" | "spec" | "specs");
    let stem = name.split('.').next().unwrap_or("");
    let test_name = stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || name.contains(".test.")
        || name.contains(".spec.");
    if dirs.iter().any(test_dir) || test_name {
        return Kind::Test;
    }
    let doc_dir = |d: &&str| matches!(*d, "doc" | "docs");
    let doc_ext = matches!(ext, "md" | "markdown" | "rst" | "adoc" | "txt");
    if dirs.iter().any(doc_dir) || doc_ext {
        return Kind::Doc;
    }
    Kind::Code
}

/// The directory part of a work-directory-relative path (`""` at the top).
pub fn parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// One directory is the other, or above it, by path parts (`src/a` is not
/// above `src/ab`). The top (`""`) is above every directory.
fn related(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| {
        outer.is_empty()
            || inner == outer
            || inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    within(a, b) || within(b, a)
}

/// Writing `rel` starts a new place, compared with the files written since
/// the last landing: a directory unrelated to all of theirs (not the same,
/// not above, not below), or a kind (code, doc) none of them is. Tests are
/// left out on both sides: writing code and then its tests (or the other way
/// round) is one piece of work.
pub fn is_new_place(batch: &[String], rel: &str) -> bool {
    if kind(rel) == Kind::Test || batch.iter().any(|f| f == rel) {
        return false;
    }
    let others: Vec<&String> = batch.iter().filter(|f| kind(f) != Kind::Test).collect();
    if others.is_empty() {
        return false;
    }
    let dir = parent(rel);
    let new_dir = !others.iter().any(|f| related(parent(f), dir));
    let new_kind = !others.iter().any(|f| kind(f) == kind(rel));
    new_dir || new_kind
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("src/a.rs"), Kind::Code);
        assert_eq!(kind("tests/a.rs"), Kind::Test);
        assert_eq!(kind("pkg/a_test.go"), Kind::Test);
        assert_eq!(kind("web/a.test.ts"), Kind::Test);
        assert_eq!(kind("py/test_a.py"), Kind::Test);
        assert_eq!(kind("docs/a.rs"), Kind::Doc);
        assert_eq!(kind("README.md"), Kind::Doc);
    }

    #[test]
    fn new_places() {
        let batch = vec!["src/a.rs".to_string()];
        assert!(!is_new_place(&[], "src/a.rs"));
        assert!(!is_new_place(&batch, "src/b.rs"));
        assert!(!is_new_place(&batch, "src/core/b.rs"));
        assert!(is_new_place(&batch, "README.md"));
    }

    #[test]
    fn directories_above_or_below_are_one_place() {
        let one = |f: &str| vec![f.to_string()];
        assert!(!is_new_place(
            &one("textkit/cli.py"),
            "textkit/ops/strings.py"
        ));
        assert!(!is_new_place(
            &one("textkit/ops/strings.py"),
            "textkit/cli.py"
        ));
        // By path parts, not by text: `src/a` is not above `src/ab`.
        assert!(is_new_place(&one("src/a/x.rs"), "src/ab/y.rs"));
        assert!(is_new_place(&one("src/a/x.rs"), "lib/y.rs"));
        // The top is above every directory.
        assert!(!is_new_place(&one("setup.py"), "pkg/a.py"));
        assert!(!is_new_place(&one("pkg/a.py"), "setup.py"));
    }

    #[test]
    fn tests_are_not_a_new_place() {
        let code = vec!["src/a.rs".to_string()];
        // Code, then its tests: not a new place, in any directory.
        assert!(!is_new_place(&code, "src/a_test.rs"));
        assert!(!is_new_place(&code, "tests/test_a.py"));
        // Tests first, then the code: nothing but tests to compare with.
        let tests = vec!["tests/test_a.py".to_string()];
        assert!(!is_new_place(&tests, "pkg/a.py"));
        assert!(!is_new_place(&tests, "docs/a.md"));
        // Code and tests, then code elsewhere: compared with the code only.
        let both = vec!["pkg/a.py".to_string(), "tests/test_a.py".to_string()];
        assert!(!is_new_place(&both, "pkg/b.py"));
        assert!(!is_new_place(&both, "tests/b.py"));
        assert!(is_new_place(&both, "lib/b.py"));
        assert!(is_new_place(&both, "pkg/README.md"));
    }
}
