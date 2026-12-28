//! Shell-aware placeholder expansion for `aigit-test.rerun` and
//! `aigit-test.block.<name>.rerun`.
//!
//! Supported placeholders: `{class}`, `{name}`, `{file}`.
//! Quoting adapts to the surrounding POSIX shell quote context so templates
//! like `-E 'binary_id(={class}) & test(={name})'` work safely alongside
//! unquoted (`pytest {file} -k {name}`) and double-quoted forms.

/// Quote `val` as a single POSIX shell word using single quotes.
fn single_quote(val: &str) -> String {
    let mut out = String::with_capacity(val.len() + 2);
    out.push('\'');
    push_single_quoted_body(&mut out, val);
    out.push('\'');
    out
}

/// Escape `val` for embedding inside an already-open single-quoted POSIX shell string.
fn push_single_quoted_body(out: &mut String, val: &str) {
    for ch in val.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

/// Expand `{class}`, `{name}`, and `{file}` placeholders in `template`
/// using shell-safe quoting for the active quote context.
pub fn expand(template: &str, class: &str, name: &str, file: Option<&str>) -> String {
    let file = file.unwrap_or("");
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len() + class.len() + name.len() + file.len());
    let mut quote = Quote::None;
    let mut i = 0;

    while i < bytes.len() {
        let rest = &template[i..];
        let matched = if rest.starts_with("{class}") {
            Some(("{class}".len(), class))
        } else if rest.starts_with("{name}") {
            Some(("{name}".len(), name))
        } else if rest.starts_with("{file}") {
            Some(("{file}".len(), file))
        } else {
            None
        };
        if let Some((len, val)) = matched {
            match quote {
                Quote::None => out.push_str(&single_quote(val)),
                Quote::Single => push_single_quoted_body(&mut out, val),
                Quote::Double => {
                    out.push('"');
                    out.push_str(&single_quote(val));
                    out.push('"');
                }
            }
            i += len;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        let ch_len = ch.len_utf8();
        match (quote, ch) {
            (Quote::None, '\\') | (Quote::Double, '\\') => {
                out.push('\\');
                i += 1;
                if i < bytes.len() {
                    let next = template[i..].chars().next().unwrap();
                    out.push(next);
                    i += next.len_utf8();
                }
                continue;
            }
            (Quote::None, '\'') => quote = Quote::Single,
            (Quote::Single, '\'') => quote = Quote::None,
            (Quote::None, '"') => quote = Quote::Double,
            (Quote::Double, '"') => quote = Quote::None,
            _ => {}
        }
        out.push(ch);
        i += ch_len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_nextest_single_quoted_filter_and_unquoted_and_double_quoted() {
        assert_eq!(
            expand(
                "cargo nextest run --no-tests=pass -E 'binary_id(={class}) & test(={name})'",
                "aigit-test::all",
                "bisect_and_notify::middle",
                Some("tests/bisect.rs"),
            ),
            "cargo nextest run --no-tests=pass -E 'binary_id(=aigit-test::all) & test(=bisect_and_notify::middle)'"
        );
        assert_eq!(
            expand(
                "pytest {file} -k {name}",
                "mod",
                "test a",
                Some("a/my test.py")
            ),
            "pytest 'a/my test.py' -k 'test a'"
        );
        assert_eq!(
            expand("echo \"x={name}\"", "", "a'b $HOME", None),
            "echo \"x=\"'a'\\''b $HOME'\"\""
        );
    }

    #[test]
    fn shell_receives_exact_literal_arguments_even_with_metacharacters() {
        let evil_class = "pkg'$(echo PWNED)";
        let evil_name = "t; \"`id`\" $PATH";
        let evil_file = "dir with spaces/a'b.rs";

        for (tpl, want) in [
            (
                "printf '%s|%s|%s' {class} {name} {file}",
                format!("{evil_class}|{evil_name}|{evil_file}"),
            ),
            (
                "printf '%s' 'binary_id(={class}) & test(={name})'",
                format!("binary_id(={evil_class}) & test(={evil_name})"),
            ),
            (
                "printf '%s' \"f={file};n={name}\"",
                format!("f={evil_file};n={evil_name}"),
            ),
        ] {
            let script = expand(tpl, evil_class, evil_name, Some(evil_file));
            let out = crate::platform::shell_command(&script).output().unwrap();
            assert!(out.status.success(), "{script}: {out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{script}");
        }
    }
}
