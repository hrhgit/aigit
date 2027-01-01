//! Stable scope keys. Keep common package names legible, but never persist
//! arbitrary test arguments or environment values (they can contain secrets).
use super::simple_words;
use aigit_plugin_kit::util::fnv1a64;

pub(super) fn changes_context(words: &[&str]) -> bool {
    matches!(words, ["cd" | "pushd" | "popd" | "export" | "unset", ..])
}

pub(super) fn remember_context(context: &mut Vec<String>, words: &[&str]) {
    if changes_context(words) && words != ["cd", "."] {
        context.extend(words.iter().map(|word| word.to_string()));
    }
}

/// Global options can appear before or after the plugin and its subcommand.
fn skip_options<'a>(mut tail: &'a [&'a str], dir: &mut Option<&'a str>) -> &'a [&'a str] {
    loop {
        match tail {
            ["--json", rest @ ..] => tail = rest,
            ["-C", path, rest @ ..] if dir.is_none() => {
                *dir = Some(*path);
                tail = rest;
            }
            _ => return tail,
        }
    }
}

fn test_command<'a>(words: &'a [&'a str]) -> Option<(&'a [&'a str], Option<&'a str>)> {
    let mut dir = None;
    let tail = match words {
        ["aigit", rest @ ..] => skip_options(rest, &mut dir).strip_prefix(&["test"])?,
        ["aigit-test", rest @ ..] => rest,
        _ => return None,
    };
    Some((skip_options(tail, &mut dir), dir))
}

/// What follows `aigit run` or `aigit-run`.
fn run_options<'a>(words: &'a [&'a str], dir: &mut Option<&'a str>) -> Option<&'a [&'a str]> {
    match words {
        ["aigit", rest @ ..] => skip_options(rest, dir).strip_prefix(&["run"]),
        ["aigit-run", rest @ ..] => Some(rest),
        _ => None,
    }
}

/// `aigit-run` holds the directory itself, also for `aigit test compare`.
/// Telling so does not require interpreting the other options. Attributing a
/// check below requires a known scope.
pub(super) fn holds_itself(words: &[&str]) -> bool {
    let options = match test_command(words) {
        Some((["compare", rest @ ..], _)) => Some(rest),
        _ => run_options(words, &mut None),
    };
    options.is_some_and(|rest| rest.windows(2).any(|pair| pair[0] == "--"))
}

/// The command given to `aigit run`, and the directory it was told to use.
pub(super) fn run_command<'a>(words: &'a [&'a str]) -> Option<(&'a [&'a str], Option<&'a str>)> {
    let mut dir = None;
    let mut options = skip_options(run_options(words, &mut dir)?, &mut dir);
    options = match options {
        ["--full", _reason, rest @ ..] => skip_options(rest, &mut dir),
        [full, rest @ ..] if full.starts_with("--full=") => skip_options(rest, &mut dir),
        _ => options,
    };
    let args = options.strip_prefix(&["--"])?;
    (!args.is_empty()).then_some((args, dir))
}

pub(in crate::core) fn is_public_check(command: &str) -> bool {
    let Some(words) = simple_words(command) else {
        return false;
    };
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    public_check(&args)
}

pub(super) fn public_check(words: &[&str]) -> bool {
    matches!(
        test_command(words),
        Some((
            [
                "fast" | "run" | "history" | "_review" | "_fast" | "_worker",
                ..
            ],
            _
        ))
    )
}

pub(in crate::core) fn is_local(command: &str) -> bool {
    if !command.contains("local") {
        return false;
    }
    let Some(words) = simple_words(command) else {
        return false;
    };
    let args: Vec<_> = words.iter().map(String::as_str).collect();
    matches!(
        test_command(&args),
        Some((["local"] | ["local", "--json"], _))
    )
}

pub(in crate::core) fn local_scope(block: &str, cmd: &str) -> String {
    format!(
        "aigit test local #{:016x}",
        fnv1a64(format!("{block}\0{cmd}").as_bytes())
    )
}

const CARGO: &[&str] = &["cargo test", "cargo check", "cargo build", "cargo clippy"];

/// The packages named first, and the arguments that follow.
fn package_args<'a>(args: &'a [&'a str]) -> Option<(Vec<String>, &'a [&'a str])> {
    let mut names = Vec::new();
    let mut remaining = args;
    while let [option, tail @ ..] = remaining {
        let (name, rest) = match (*option, tail) {
            ("-p" | "--package", [name, rest @ ..]) => (*name, rest),
            (word, _) => match word.strip_prefix("--package=") {
                Some(name) => (name, tail),
                None => break,
            },
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return None;
        }
        names.push(name.to_owned());
        remaining = rest;
    }
    (!names.is_empty()).then_some((names, remaining))
}

pub(super) fn extend(scopes: &mut Vec<String>, kind: &str, words: &[&str], options: &[String]) {
    let args = &words[kind.split_whitespace().count()..];
    let mut add = |key: String| {
        if !scopes.contains(&key) {
            scopes.push(key);
        }
    };
    if options.is_empty() {
        if args.is_empty() || (kind.ends_with("pytest") && matches!(args, ["-q"] | ["--quiet"])) {
            add(kind.to_string());
            return;
        }
        if CARGO.contains(&kind) && args == ["--workspace"] {
            add(format!("{kind} --workspace"));
            return;
        }
    }
    let digest = |args: &[&str]| {
        let bytes = serde_json::to_vec(&(options, args)).expect("string lists serialize");
        format!("#{:016x}", fnv1a64(&bytes))
    };
    // One key for each package, so that a later run which adds a package still
    // answers for the others.
    if CARGO.contains(&kind)
        && let Some((names, rest)) = package_args(args)
    {
        let plain = options.is_empty() && rest.is_empty();
        for name in names {
            let key = format!("{kind} -p {name}");
            add(if plain {
                key
            } else {
                format!("{key} {}", digest(rest))
            });
        }
        return;
    }
    add(format!("{kind} {}", digest(args)));
}

pub(in crate::core) fn covers(passed: &str, failed: &str) -> bool {
    if passed == failed {
        return true;
    }
    // A bare cargo command can select only default-members. Only the
    // explicit workspace command proves coverage of plain package checks.
    let Some(kind) = passed.strip_suffix(" --workspace") else {
        return false;
    };
    CARGO.contains(&kind)
        && (failed == kind
            || failed
                .split_once(" -p ")
                .is_some_and(|(prefix, name)| prefix == kind && !name.contains(' ')))
}
