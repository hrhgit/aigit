use super::*;
use crate::packages::{Language, Workspace};

// go test -json mixes package/test events and compiler events. A test failure
// without the closing package result is incomplete, as is a dangling build.
fn failures(output: &str, testing: bool) -> Option<BTreeSet<String>> {
    let mut started = BTreeSet::new();
    let mut finished = BTreeSet::new();
    let mut failed = BTreeSet::new();
    let mut cases = BTreeSet::new();
    let mut builds = BTreeSet::new();
    let mut compiling = BTreeSet::new();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        let row: Value = serde_json::from_str(line).ok()?;
        let action = row["Action"].as_str()?;
        if matches!(action, "build-output" | "build-fail") {
            let id = row["ImportPath"].as_str()?;
            if action == "build-fail" {
                builds.insert(id.to_owned());
            } else {
                compiling.insert(id.to_owned());
            }
            continue;
        }
        if !testing {
            return None;
        }
        let pkg = row["Package"].as_str()?.to_owned();
        if action == "start" {
            if !started.insert(pkg) {
                return None;
            }
            continue;
        }
        if !started.contains(&pkg) || finished.contains(&pkg) {
            return None;
        }
        match action {
            "pass" | "fail" | "skip" if row["Test"].is_null() => {
                finished.insert(pkg.clone());
                if action == "fail" {
                    if let Some(build) = row["FailedBuild"].as_str() {
                        builds.insert(build.into());
                    }
                    failed.insert(pkg);
                }
            }
            "fail" => {
                cases.insert(pkg);
            }
            "output" | "run" | "pause" | "cont" | "bench" | "pass" | "skip" => (),
            _ => return None,
        }
    }
    if started != finished
        || !cases.is_subset(&failed)
        || !compiling.is_subset(&builds)
        || testing && failed.is_empty()
    {
        return None;
    }
    for build in builds {
        let name = build
            .split_once(" [")
            .map_or(build.as_str(), |(name, _)| name);
        failed.insert(name.to_owned());
    }
    (!failed.is_empty()).then_some(failed)
}

pub(super) fn disjoint(root: &Path, cmd: &str, output: &str, paths: &[String]) -> Option<bool> {
    if !cmd.split_ascii_whitespace().any(|s| s == "-json")
        || paths.iter().any(|p| !p.ends_with(".go"))
    {
        return None;
    }
    let failed = failures(output, cmd.split_ascii_whitespace().nth(1) == Some("test"))?;
    let mut workspace = Workspace::load(root, paths, Language::Go).ok()??;
    let scope = workspace.scope(paths).ok()?;
    Some(failed.iter().all(|name| {
        scope.go.contains(name)
            && !scope.changed.contains(name)
            && !scope.affected.iter().any(|a| a.package == *name)
    }))
}
