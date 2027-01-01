use super::*;
use crate::config::Config;
use aigit_diagnostics_kit::{
    Diagnostic, build,
    review::{Reply, Request, Test},
};
use aigit_plugin_kit::{
    aigit,
    junit::{self, CaseStatus},
};

fn cases(
    repo: &Repo,
    root: &Path,
    command: &str,
    since: SystemTime,
) -> Option<(String, Vec<Test>)> {
    let units = Config::load(repo).ok()?.units();
    let mut matches = units
        .iter()
        .filter(|u| !u.report.is_empty() && u.cmd.trim() == command);
    let unit = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut tests = Vec::new();
    for path in junit::find_reports(root, &unit.report).ok()? {
        let file = root.join(path).canonicalize().ok()?;
        if !file.starts_with(root) || file.metadata().ok()?.modified().ok()? <= since {
            return None;
        }
        let xml = std::fs::read_to_string(file).ok()?;
        for case in junit::xml::parse_junit_xml(&xml, Some(root)).ok()? {
            if case.status == CaseStatus::Fail {
                tests.push(Test {
                    class: case.class().into(),
                    name: case.raw_name().into(),
                    file: case.file,
                });
            }
        }
    }
    (!tests.is_empty()).then(|| (unit.key.clone(), tests))
}

pub(super) fn review(
    repo: &Repo,
    root: &Path,
    s: &Sample,
    cmd: &str,
    diagnostics: Option<Vec<Diagnostic>>,
    output: &str,
) -> Option<BTreeSet<String>> {
    let (block, tests) = if diagnostics.is_some() {
        (None, vec![])
    } else {
        if output.lines().any(|l| {
            serde_json::from_str::<Value>(l).is_ok_and(|v| v["message"]["level"] == "error")
        }) {
            return None;
        }
        let (block, tests) = cases(repo, root, cmd, s.since)?;
        (Some(block), tests)
    };
    let req = Request {
        base: s.base.clone(),
        version: s.version.clone(),
        definition: s.definition.clone(),
        command_hash: s.command.clone(),
        block,
        system: build::system(root, &[], cmd),
        diagnostics: diagnostics.unwrap_or_default(),
        tests,
    };
    // Reuse the queued, isolated comparison, including its checks of the build environment.
    let mut command = aigit::command(root);
    command.args(["test", "_review", "--json"]);
    let out = aigit::output_result(&mut command, Some(&serde_json::to_vec(&req).ok()?)).ok()?;
    if out.code != 0 {
        return None;
    }
    let reply: Reply = serde_json::from_slice(&out.stdout).ok()?;
    let commits = matched(&req, &reply)?;
    if let Some(main) = &reply.main
        && repo.main_commit().ok()?.as_ref() != Some(main)
    {
        return None;
    }
    for (commit, dir) in &commits {
        if Path::new(dir).canonicalize().ok()? == root.canonicalize().ok()? {
            return None;
        }
        let change = git::trailers(&repo.commit_message(commit).ok()?, "Aigit-Change").pop()?;
        if s.change.as_ref() == Some(&change) {
            return None;
        }
    }
    Some(commits.into_iter().map(|(id, _)| id.to_owned()).collect())
}

fn matched<'a>(req: &Request, r: &'a Reply) -> Option<Vec<(&'a str, &'a str)>> {
    if let Some(retry) = &r.retry {
        if retry.state != "pass"
            || retry.version != req.version
            || r.main.as_ref().is_some_and(|main| main != &retry.main)
        {
            return None;
        }
    } else if r.tests.iter().any(|t| t.fixed) {
        return None;
    }
    if req.tests.is_empty() {
        let origin = r.origin.as_ref().filter(|o| o.all_errors)?;
        return Some(vec![(&origin.commit, origin.dir.as_deref()?)]);
    }
    let expected: BTreeSet<_> = req.tests.iter().map(|t| (&t.class, &t.name)).collect();
    let actual: BTreeSet<_> = r
        .tests
        .iter()
        .map(|m| (&m.test.class, &m.test.name))
        .collect();
    if r.main.is_none()
        || expected != actual
        || actual.len() != r.tests.len()
        || expected.len() != req.tests.len()
    {
        return None;
    }
    r.tests
        .iter()
        .map(|t| Some((t.commit.as_str(), t.dir.as_deref()?)))
        .collect()
}
