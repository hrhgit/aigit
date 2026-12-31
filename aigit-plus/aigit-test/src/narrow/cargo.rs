//! What a `cargo test` command selects, and the same command for fewer packages.

use crate::glob;
use crate::packages::{Language, Target, Workspace};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::Path;

pub(super) enum Asked {
    /// Builds, checks and the like. Nothing here is about them.
    NoTests,
    /// Perhaps tests, in a form that is not understood.
    Unreadable,
    Tests(Tests),
}

pub(super) struct Tests {
    /// Up to and including `test`.
    head: Vec<OsString>,
    args: Vec<Arg>,
    /// From `--` on.
    tail: Vec<OsString>,
    /// Picks tests by name.
    pub named: bool,
    /// The features asked for may belong to a package that is left out.
    pub features: bool,
}

struct Arg {
    words: Vec<OsString>,
    kind: Kind,
}

enum Kind {
    Workspace,
    Package(String),
    Exclude(String),
    /// Only this kind of target, and perhaps of this name. Cargo fails when no
    /// selected package has one.
    Target(&'static str, String),
    /// All targets of a kind, which may well be none.
    Targets(&'static str),
    Other,
}

const NO_TESTS: &[&str] = &[
    "add", "b", "bench", "build", "c", "check", "clean", "clippy", "d", "doc", "fetch", "fix",
    "fmt", "metadata", "r", "run", "rustc", "rustdoc", "tree", "update",
];

/// Options followed by a value. One that is missing here makes the value look
/// like the name of a test, and the command runs as it is.
const WITH_VALUE: &[&str] = &[
    "--bench",
    "--bin",
    "--color",
    "--config",
    "--example",
    "--exclude",
    "--features",
    "--jobs",
    "--lockfile-path",
    "--manifest-path",
    "--message-format",
    "--package",
    "--profile",
    "--target",
    "--target-dir",
    "--test",
    "-C",
    "-F",
    "-Z",
    "-j",
    "-p",
];

/// The same for the test program itself.
const HARNESS_WITH_VALUE: &[&str] = &[
    "--color",
    "--format",
    "--logfile",
    "--shuffle-seed",
    "--skip",
    "--test-threads",
    "-Z",
];

pub(super) fn read(argv: &[OsString]) -> Asked {
    let Some(words) = argv
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return Asked::Unreadable;
    };
    let program = Path::new(words[0]).file_stem().and_then(|s| s.to_str());
    if program != Some("cargo") {
        return Asked::Unreadable;
    }
    let mut at = 1;
    let subcommand = loop {
        let Some(word) = words.get(at) else {
            return Asked::NoTests;
        };
        at += 1;
        match *word {
            "-C" => return Asked::Unreadable,
            word if WITH_VALUE.contains(&word) => at += 1,
            word if word.starts_with(['-', '+']) => {}
            word => break word,
        }
    };
    match subcommand {
        "test" | "t" => {}
        word if NO_TESTS.contains(&word) => return Asked::NoTests,
        _ => return Asked::Unreadable,
    }
    let end = words[at..]
        .iter()
        .position(|word| *word == "--")
        .map_or(words.len(), |i| at + i);
    let mut tests = Tests {
        head: argv[..at].to_vec(),
        args: Vec::new(),
        tail: argv[end..].to_vec(),
        named: names_tests(words[end..].get(1..).unwrap_or_default()),
        features: false,
    };
    while at < end {
        let (name, attached) = split(words[at]);
        let from = at;
        at += 1;
        let value = attached.or_else(|| {
            let value = WITH_VALUE.contains(&name) && at < end;
            value.then(|| {
                at += 1;
                words[at - 1]
            })
        });
        let owned = || value.unwrap_or_default().to_owned();
        let kind = match name {
            "-h" | "--help" | "--no-run" => return Asked::NoTests,
            "-C" | "--manifest-path" => return Asked::Unreadable,
            "--workspace" | "--all" => Kind::Workspace,
            "-p" | "--package" => Kind::Package(owned()),
            "--exclude" => Kind::Exclude(owned()),
            "--test" => Kind::Target("test", owned()),
            "--bin" => Kind::Target("bin", owned()),
            "--example" => Kind::Target("example", owned()),
            "--bench" => Kind::Target("bench", owned()),
            "--lib" | "--doc" => Kind::Target("lib", "*".into()),
            "--tests" => Kind::Targets("test"),
            "--bins" => Kind::Targets("bin"),
            "--examples" => Kind::Targets("example"),
            "--benches" => Kind::Targets("bench"),
            _ => {
                tests.features |= matches!(name, "-F" | "--features");
                tests.named |= !name.starts_with('-');
                Kind::Other
            }
        };
        let words = argv[from..at].to_vec();
        tests.args.push(Arg { words, kind });
    }
    Asked::Tests(tests)
}

/// `--name=value`, and `-pvalue` for the short ones.
fn split(word: &str) -> (&str, Option<&str>) {
    if word.starts_with("--") {
        return word
            .split_once('=')
            .map_or((word, None), |(name, value)| (name, Some(value)));
    }
    match word.get(..2) {
        Some(name) if word.len() > 2 && WITH_VALUE.contains(&name) => {
            let value = &word[2..];
            (name, Some(value.strip_prefix('=').unwrap_or(value)))
        }
        _ => (word, None),
    }
}

fn names_tests(harness: &[&str]) -> bool {
    let mut args = harness.iter();
    while let Some(arg) = args.next() {
        if !arg.starts_with('-') {
            return true;
        }
        if HARNESS_WITH_VALUE.contains(arg) {
            args.next();
        }
    }
    false
}

impl Kind {
    fn in_package(&self, targets: &[Target]) -> bool {
        let is = |target: &Target, kind: &str| {
            let library = ["lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"];
            target
                .kind
                .iter()
                .any(|k| k == kind || (kind == "lib" && library.contains(&k.as_str())))
        };
        match self {
            Self::Target(kind, name) => targets
                .iter()
                .any(|t| is(t, kind) && glob::matches(name, &t.name)),
            // Unit tests are in there too.
            Self::Targets("test") => true,
            Self::Targets(kind) => targets.iter().any(|t| is(t, kind)),
            _ => false,
        }
    }

    fn picks_targets(&self) -> bool {
        matches!(self, Self::Target(..) | Self::Targets(_))
    }
}

impl Tests {
    /// The packages this tests, or `None` when Cargo has to say.
    pub fn packages(&self, workspace: &Workspace, dir: &Path) -> Option<BTreeSet<String>> {
        let matching = |spec: &str| -> Option<Vec<String>> {
            let name = spec.split_once('@').map_or(spec, |(name, _)| name);
            let found: Vec<String> = workspace
                .names(Language::Cargo)
                .filter(|package| glob::matches(name, package))
                .map(str::to_owned)
                .collect();
            (!found.is_empty()).then_some(found)
        };
        let mut packages = BTreeSet::new();
        let mut any = false;
        for arg in &self.args {
            match &arg.kind {
                Kind::Workspace => {
                    packages.extend(workspace.names(Language::Cargo).map(str::to_owned))
                }
                Kind::Package(spec) => packages.extend(matching(spec)?),
                _ => continue,
            }
            any = true;
        }
        if !any {
            packages.extend(workspace.selected_in(dir)?);
        }
        for arg in &self.args {
            if let Kind::Exclude(spec) = &arg.kind {
                for name in matching(spec)? {
                    packages.remove(&name);
                }
            }
        }
        if self.picks_targets() {
            packages.retain(|package| {
                let targets = workspace.targets(package);
                self.args.iter().any(|arg| arg.kind.in_package(targets))
            });
        }
        Some(packages)
    }

    pub fn picks_targets(&self) -> bool {
        self.args.iter().any(|arg| arg.kind.picks_targets())
    }

    /// The same command for `packages`, a part of what it selects.
    pub fn only(&self, workspace: &Workspace, packages: &[String]) -> Vec<OsString> {
        let mut argv = self.head.clone();
        for package in packages {
            argv.extend(["-p".into(), package.into()]);
        }
        for arg in &self.args {
            let keep = match &arg.kind {
                Kind::Workspace | Kind::Package(_) | Kind::Exclude(_) => false,
                Kind::Target(..) => packages
                    .iter()
                    .any(|package| arg.kind.in_package(workspace.targets(package))),
                Kind::Targets(_) | Kind::Other => true,
            };
            if keep {
                argv.extend(arg.words.iter().cloned());
            }
        }
        argv.extend(self.tail.iter().cloned());
        argv
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn argv(line: &str) -> Vec<OsString> {
        line.split(' ').map(OsString::from).collect()
    }

    fn tests_of(line: &str) -> Tests {
        match read(&argv(line)) {
            Asked::Tests(tests) => tests,
            _ => panic!("{line}"),
        }
    }

    #[test]
    fn tells_tests_from_other_commands_and_named_tests_from_wide_ones() {
        for line in ["cargo check -p a", "cargo -q build", "cargo test --no-run"] {
            assert!(matches!(read(&argv(line)), Asked::NoTests), "{line}");
        }
        for line in [
            "sh -c x",
            "cargo nextest run",
            "cargo test --manifest-path x/Cargo.toml",
        ] {
            assert!(matches!(read(&argv(line)), Asked::Unreadable), "{line}");
        }
        for line in [
            "cargo test",
            "cargo +nightly --offline test --workspace -j 2",
            "/bin/cargo t -pa --test all -- --test-threads 1 --nocapture",
        ] {
            assert!(!tests_of(line).named, "{line}");
        }
        for line in [
            "cargo test create",
            "cargo test -p a --test all create::",
            "cargo test -- --skip x create",
            // An option nobody told us about: better to run too much.
            "cargo test --new-option value",
        ] {
            assert!(tests_of(line).named, "{line}");
        }
        assert!(tests_of("cargo test --features=x").features);
    }

    #[test]
    fn selects_and_rewrites_packages_the_way_cargo_does() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |file: &str, text: &str| {
            let path = root.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nresolver = \"3\"\nmembers = [\"p/*\"]\ndefault-members = [\"p/kit-a\", \"p/tool\"]\n",
        );
        for name in ["kit-a", "kit-b", "tool"] {
            write(
                &format!("p/{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n"),
            );
        }
        write("p/kit-a/src/lib.rs", "");
        write("p/kit-b/src/lib.rs", "");
        write("p/kit-b/tests/all.rs", "");
        write("p/tool/src/main.rs", "fn main() {}");
        let workspace = Workspace::load(root, &[], Language::Cargo)
            .unwrap()
            .unwrap();
        let selected = |line: &str, dir: &str| {
            let packages = tests_of(line).packages(&workspace, &root.join(dir));
            packages.map(|p| p.into_iter().collect::<Vec<_>>().join(" "))
        };
        for (line, dir, packages) in [
            ("cargo test", "", "kit-a tool"),
            ("cargo test", "p/kit-b/src", "kit-b"),
            ("cargo test --workspace", "p/tool", "kit-a kit-b tool"),
            ("cargo test --all --exclude tool", "", "kit-a kit-b"),
            (
                "cargo test -p kit-* --package=tool@0.0.0",
                "",
                "kit-a kit-b tool",
            ),
            ("cargo test --workspace --test all", "", "kit-b"),
            ("cargo test --workspace --lib", "", "kit-a kit-b"),
        ] {
            assert_eq!(selected(line, dir).as_deref(), Some(packages), "{line}");
        }
        assert_eq!(selected("cargo test -p missing", ""), None);

        let only = |line: &str, package: &str| {
            let argv = tests_of(line).only(&workspace, &[package.into()]);
            let line = argv.join(std::ffi::OsStr::new(" "));
            line.into_string().unwrap()
        };
        assert_eq!(
            only(
                "cargo -q test --offline --workspace --exclude kit-a -- --nocapture",
                "tool"
            ),
            "cargo -q test -p tool --offline -- --nocapture"
        );
        // Cargo refuses `--lib` when nothing selected has a library.
        let line = "cargo test --lib --bins";
        assert_eq!(only(line, "tool"), "cargo test -p tool --bins");
        assert_eq!(only(line, "kit-a"), "cargo test -p kit-a --lib --bins");
    }
}
