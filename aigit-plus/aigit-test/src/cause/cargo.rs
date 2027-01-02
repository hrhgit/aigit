use super::*;
use crate::attribution::Owners;
use aigit_diagnostics_kit::cargo::{build_input, metadata_command, resolve};

pub(super) fn disjoint(
    repo: &Repo,
    root: &Path,
    base: &str,
    failed: &[String],
    changed: &[String],
) -> Option<bool> {
    if changed.iter().any(|path| build_input(Path::new(path))) {
        return None;
    }
    let out = metadata_command(root).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let resolved = resolve(root, &out.stdout)?;
    let mut inputs = resolved.manifests;
    inputs.extend(resolved.graph.build_scripts().iter().cloned());
    // Only ask Git for the build inputs identified by metadata.
    let mut args = vec!["--literal-pathspecs", "ls-tree", "-z", base, "--"];
    for path in &inputs {
        args.push(path.to_str()?);
    }
    let tracked = repo.checked(&args).ok()?.records();
    if tracked.len() != inputs.len()
        || tracked
            .iter()
            .any(|row| !row.starts_with("100644 blob ") && !row.starts_with("100755 blob "))
    {
        return None;
    }
    resolved.graph.disjoint(failed, changed)
}

// rustc E0061 links the call to the declaration in a child span. Check the exact
// signature against both revisions, even when another file in the package moved.
pub(super) fn interface(repo: &Repo, root: &Path, sample: &Sample, text: &str) -> Option<Value> {
    for line in text.lines().filter(|l| l.trim_start().starts_with('{')) {
        let item: Value = serde_json::from_str(line).ok()?;
        let msg = &item["message"];
        if item["reason"] != "compiler-message" || msg["code"]["code"] != "E0061" {
            continue;
        }
        for child in msg["children"].as_array()? {
            for span in child["spans"].as_array()? {
                if span["is_primary"] != true {
                    continue;
                }
                let path = span["file_name"].as_str()?;
                let row = span["line_start"].as_u64()?;
                let source = span["text"][0]["text"].as_str()?;
                let (signature, _) = source.split_once('{')?;
                let (_, args) = signature.split_once("fn ")?;
                let (name, _) = args.split_once('(')?;
                if name.is_empty() || !signature.contains(')') {
                    continue;
                }
                let range = format!("{row},{row}");
                let blame = repo
                    .ok(&[
                        "blame",
                        "--first-parent",
                        "--porcelain",
                        "-L",
                        &range,
                        &sample.base,
                        "--",
                        path,
                    ])
                    .ok()?;
                let commit = blame.split_whitespace().next()?;
                if !blame.lines().any(|l| l.strip_prefix('\t') == Some(source)) {
                    return None;
                }
                let parent = format!("{commit}^1");
                let diff = repo
                    .ok(&["diff", "-U0", &parent, commit, "--", path])
                    .ok()?;
                let decl = format!("fn {name}(");
                let arity = |line: &str| {
                    let (_, rest) = line.split_once(&decl)?;
                    let (params, _) = rest.split_once(')')?;
                    if params.contains(['(', '<', '[']) {
                        return None;
                    }
                    Some(params.split(',').filter(|p| !p.trim().is_empty()).count())
                };
                let now = arity(signature)?;
                let mut previous = diff.lines().filter_map(|l| arity(l.strip_prefix('-')?));
                if previous.next()? == now || previous.next().is_some() {
                    continue;
                }
                let owners = Owners::load(repo, [commit].into_iter()).ok()?;
                let dir = owners.local_dir(commit)?;
                if Path::new(dir).canonicalize().ok()? == root.canonicalize().ok()? {
                    return None;
                }
                return Some(json!({"commit":commit,"dir":dir,"path":path,"line":row,"name":name}));
            }
        }
    }
    None
}
