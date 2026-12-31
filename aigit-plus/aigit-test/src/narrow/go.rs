//! Replace just the package pattern. Go may take flags on either side of it.
use super::{Asked, Tests};
use std::ffi::OsString;

pub(super) fn read(argv: &[OsString]) -> Asked {
    if !argv.get(1).is_some_and(|arg| arg == "test") {
        return Asked::NoTests;
    }
    let mut pattern = None;
    let mut args = argv.iter().enumerate().skip(2);
    while let Some((index, arg)) = args.next() {
        let Some(word) = arg.to_str() else {
            return Asked::Unreadable;
        };
        if word == "./..." && pattern.is_none() {
            pattern = Some(index);
            continue;
        }
        let (flag, value) = word
            .split_once('=')
            .map_or((word, None), |(k, v)| (k, Some(v)));
        match flag {
            "-run" | "-count" | "-timeout" | "-parallel" | "-cpu" | "-shuffle" | "-bench"
            | "-benchtime" | "-skip" | "-p" => {
                if value.is_none() && args.next().is_none() {
                    return Asked::Unreadable;
                }
            }
            "-v" | "-json" | "-short" | "-failfast" | "-cover" => {}
            // Other patterns and flags that might change package discovery
            // (e.g. -tags or -modfile) are for Go itself to interpret.
            _ => return Asked::Unreadable,
        }
    }
    match pattern {
        Some(index) => Asked::Tests(Tests::Go(index)),
        None => Asked::Unreadable,
    }
}
