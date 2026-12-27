use super::source_scan::{Tok, tokenize_with_lines};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct TestTarget<'a> {
    name: Option<&'a str>,
    path: Option<&'a str>,
}

fn explicit_targets(manifest: &str) -> Option<Vec<PathBuf>> {
    let mut section = "";
    let mut autotests = true;
    let mut tests = Vec::<TestTarget<'_>>::new();
    for line in manifest.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            section = line;
            if section == "[[test]]" {
                tests.push(TestTarget::default());
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match (section, key.trim()) {
            ("[package]", "autotests") => autotests = value != "false",
            ("[[test]]", "name") => tests.last_mut().unwrap().name = Some(unquote(value)),
            ("[[test]]", "path") => tests.last_mut().unwrap().path = Some(unquote(value)),
            _ => {}
        }
    }
    (!autotests).then(|| {
        tests
            .into_iter()
            .map(|test| match test.path {
                Some(path) => PathBuf::from(path),
                None => Path::new("tests")
                    .join(test.name.expect("test target name"))
                    .with_extension("rs"),
            })
            .collect()
    })
}

fn unquote(value: &str) -> &str {
    value.trim_matches(['"', '\''])
}

fn source_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|err| panic!("resolve {}: {err}", path.display()))
}

fn registered_modules(entry: &Path) -> impl Iterator<Item = PathBuf> {
    let source =
        fs::read_to_string(entry).unwrap_or_else(|err| panic!("read {}: {err}", entry.display()));
    let parent = entry.parent().unwrap().to_path_buf();
    let tokens: Vec<_> = tokenize_with_lines(&source)
        .into_iter()
        .map(|(_, token)| token)
        .collect();
    let mut depth = 0usize;
    (0..tokens.len()).filter_map(move |index| {
        match tokens[index] {
            Tok::Punct('{') => depth += 1,
            Tok::Punct('}') => depth -= 1,
            _ => {}
        }
        if depth != 0 {
            return None;
        }
        let [Tok::Ident(keyword), Tok::Ident(name), Tok::Punct(';'), ..] = &tokens[index..] else {
            return None;
        };
        if keyword != "mod" {
            return None;
        }
        if index >= 6
            && let [
                Tok::Punct('#'),
                Tok::Punct('['),
                Tok::Ident(attr),
                Tok::Punct('='),
                Tok::Str(path),
                Tok::Punct(']'),
            ] = &tokens[index - 6..index]
            && attr == "path"
        {
            return Some(parent.join(path));
        }
        Some(parent.join(name).with_extension("rs"))
    })
}

pub fn check_test_targets(package: &Path) -> Vec<String> {
    let manifest = fs::read_to_string(package.join("Cargo.toml")).expect("read package Cargo.toml");
    let Some(targets) = explicit_targets(&manifest) else {
        return Vec::new();
    };
    let tests_dir = package.join("tests");
    if !tests_dir.is_dir() {
        return Vec::new();
    }
    let mut registered = BTreeSet::new();
    let mut group_entries = Vec::new();
    for target in &targets {
        let entry = package.join(target);
        registered.insert(source_path(&entry));
        for module in registered_modules(&entry).filter(|module| module.is_file()) {
            let module = source_path(&module);
            if module.parent() == Some(tests_dir.as_path()) {
                registered.insert(module);
                if group_entries.last() != Some(target) {
                    group_entries.push(target.clone());
                }
            }
        }
    }

    let groups = group_entries
        .iter()
        .map(|entry| entry.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let mut missing = Vec::new();
    for entry in fs::read_dir(&tests_dir).expect("read tests directory") {
        let file = entry.expect("read test directory entry").path();
        if file.extension().is_some_and(|ext| ext == "rs")
            && file.is_file()
            && !registered.contains(&source_path(&file))
        {
            let manifest = package.join("Cargo.toml");
            let module = file.file_stem().unwrap().to_string_lossy();
            let mut hint = format!("add a [[test]] entry in {}", manifest.display());
            if !groups.is_empty() {
                hint.push_str(&format!(
                    " or add `mod {module};` to the appropriate entry ({groups})"
                ));
            }
            missing.push(format!("{} is not registered: {hint}", file.display()));
        }
    }
    missing.sort();
    missing
}
