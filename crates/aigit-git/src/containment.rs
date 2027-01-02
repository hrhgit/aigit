//! Check whether a peer version is fully represented in the local history.
//! Callers supply repository reads so each can reuse its existing Git backend.

pub fn contains<'a>(
    head: Option<&str>,
    field: impl Fn(&str) -> Option<&'a str>,
    ancestor: impl Fn(&str, &str) -> bool,
    tree_equals: impl FnOnce(&str, &str) -> bool,
    has_base: impl FnOnce(&str) -> bool,
    cherry: impl FnOnce(&[&str]) -> Option<String>,
) -> bool {
    let Some(my_head) = head.filter(|s| !s.is_empty()) else {
        return false;
    };
    let value = |key: &str| field(key).filter(|s| !s.is_empty());
    let other_base = value("base");
    let Some(other_head) = value("head") else {
        return value("commit")
            .is_some_and(|commit| other_base != Some(commit) && ancestor(commit, my_head));
    };
    if other_base == Some(other_head)
        || !value("tree").is_some_and(|tree| tree_equals(other_head, tree))
    {
        return false;
    }
    if ancestor(other_head, my_head) {
        return true;
    }
    let mut args = vec!["cherry", my_head, other_head];
    if let Some(base) = other_base.filter(|base| has_base(base)) {
        args.push(base);
    }
    cherry(&args)
        .as_deref()
        .is_some_and(parse_cherry_all_present)
}

/// True iff `git cherry` output lists at least one equivalent (`- `) commit and
/// zero missing (`+ `) commits.
fn parse_cherry_all_present(stdout: &str) -> bool {
    let mut saw_minus = false;
    for line in stdout.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if line.starts_with("+ ") {
            return false;
        }
        if line.starts_with("- ") {
            saw_minus = true;
        } else {
            return false;
        }
    }
    saw_minus
}

#[cfg(test)]
mod tests {
    use super::parse_cherry_all_present;

    #[test]
    fn cherry_output_requires_at_least_one_minus_and_no_plus() {
        assert!(!parse_cherry_all_present(""));
        assert!(!parse_cherry_all_present("\n"));
        assert!(parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\n"
        ));
        assert!(parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\r\n- 2222222222222222222222222222222222222222\r\n"
        ));
        assert!(!parse_cherry_all_present(
            "- 1111111111111111111111111111111111111111\n+ 2222222222222222222222222222222222222222\n"
        ));
        assert!(!parse_cherry_all_present(
            "+ 1111111111111111111111111111111111111111\n"
        ));
        assert!(!parse_cherry_all_present("unexpected output\n"));
    }
    #[test]
    fn cherry_parser_matches_only_when_all_commits_present() {
        assert!(!parse_cherry_all_present(""));
        assert!(parse_cherry_all_present(
            "- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        ));
        assert!(!parse_cherry_all_present(
            "- aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n+ bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n"
        ));
        assert!(!parse_cherry_all_present(
            "+ aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"
        ));
    }
}
