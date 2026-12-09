//! What main brought into the directory, file by file, and where in each
//! file: what the agent read before is what the directory held (the newest
//! version recorded there); main's new content is merged into that as git
//! would, and only what the merge changed counts. The agent's own work
//! coming back from main (its landing, perhaps changed further since) is
//! already in what it held and changes nothing.

use super::place::Place;
use super::run::{git, git_code};
use std::collections::BTreeMap;

/// The most stretches of lines named for one file.
const MAX_STRETCHES: usize = 4;

/// The files among `main_files` (changed by main between `start` and `base`)
/// whose content in the directory changed, each with where (`第 3 行、第 10–12 行`,
/// for Markdown also under which headings; empty when that cannot be said).
/// `before`: the version the directory held, `None` when it held main at
/// `start`. Files the merge cannot tell apart from the agent's own work
/// (git would stop at a conflict in them) are left out: a file of its own
/// changed further after landing is the usual one, and main did not change
/// it under the agent's hands (the directory follows main only when it
/// does not change the agent's own files).
pub fn brought_for(
    place: &Place,
    start: &str,
    before: Option<&str>,
    base: &str,
    main_files: &[String],
) -> BTreeMap<String, String> {
    if main_files.is_empty() {
        return BTreeMap::new();
    }
    let (from, to, left_out) = match before {
        None => (start.to_string(), base.to_string(), Vec::new()),
        Some(before) => match merged(place, start, before, base) {
            Some((tree, conflicted)) => (before.to_string(), tree, conflicted),
            // A git without `merge-tree --write-tree` (before 2.38): as it
            // was, every file whose content differs from main's.
            None => (before.to_string(), base.to_string(), Vec::new()),
        },
    };
    let mut args = vec![
        "diff",
        "--name-status",
        "--no-renames",
        "-z",
        &from,
        &to,
        "--",
    ];
    args.extend(main_files.iter().map(String::as_str));
    let changed = git(&place.root, &args).unwrap_or_default();
    let mut found = BTreeMap::new();
    let mut fields = changed.split('\0');
    while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
        if path.is_empty() || left_out.iter().any(|c| c == path) {
            continue;
        }
        let whole = match status {
            "A" => "新加的文件",
            "D" => "删掉了",
            _ => "",
        };
        found.insert(path.to_string(), whole.to_string());
    }
    // Line by line only for files changed in place.
    let paths: Vec<String> = found
        .iter()
        .filter(|(_, whole)| whole.is_empty())
        .map(|(p, _)| p.clone())
        .collect();
    for (path, hunks) in hunks(place, &from, &to, &paths) {
        if let Some(slot) = found.get_mut(&path) {
            let headings = if is_markdown(&path) {
                let text = git(&place.root, &["cat-file", "blob", &format!("{to}:{path}")]);
                headings(&text.unwrap_or_default(), &hunks)
            } else {
                Vec::new()
            };
            *slot = where_text(&hunks, &headings);
        }
    }
    found
}

/// `before` with main's changes since `start` merged in, as git would: the
/// tree, and the files git would stop at. `None` when git cannot say.
fn merged(place: &Place, start: &str, before: &str, base: &str) -> Option<(String, Vec<String>)> {
    let merge_base = format!("--merge-base={start}");
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        &merge_base,
        before,
        base,
    ];
    let (code, out) = git_code(&place.root, &args).ok()?;
    let mut lines = out.lines();
    let tree = lines.next()?.trim().to_string();
    let conflicted = if code == 1 {
        lines
            .map(str::to_string)
            .filter(|l| !l.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    Some((tree, conflicted))
}

/// One stretch the merge changed, in the file as it is now: from line
/// `start`, `len` lines (`len` 0: `removed` lines taken out after `start`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub start: usize,
    pub len: usize,
    pub removed: usize,
}

/// The stretches each file changed between two commits.
fn hunks(place: &Place, from: &str, to: &str, paths: &[String]) -> BTreeMap<String, Vec<Hunk>> {
    if paths.is_empty() {
        return BTreeMap::new();
    }
    let mut args = vec![
        "-c",
        "core.quotePath=false",
        "diff",
        "-U0",
        "--no-color",
        "--no-ext-diff",
        "--no-renames",
        from,
        to,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    parse_hunks(&git(&place.root, &args).unwrap_or_default())
}

/// The stretches in `git diff -U0` output, by file (the new side's path).
pub fn parse_hunks(patch: &str) -> BTreeMap<String, Vec<Hunk>> {
    let mut all: BTreeMap<String, Vec<Hunk>> = BTreeMap::new();
    let (mut old_path, mut path, mut in_header) = (None::<String>, None::<String>, false);
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            (old_path, path, in_header) = (None, None, true);
        } else if in_header && let Some(p) = line.strip_prefix("--- ") {
            old_path = side_path(p, "a/");
        } else if in_header && let Some(p) = line.strip_prefix("+++ ") {
            path = side_path(p, "b/").or(old_path.clone());
            in_header = false;
        } else if let (Some(at), Some(p)) = (line.strip_prefix("@@ -"), &path)
            && let Some(hunk) = parse_header(at)
        {
            in_header = false;
            all.entry(p.clone()).or_default().push(hunk);
        }
    }
    all
}

/// `a/x` or `"b/x y"` in a patch header; `None` for `/dev/null`.
fn side_path(p: &str, prefix: &str) -> Option<String> {
    let p = p.trim_end();
    let p = match p.strip_prefix('"').and_then(|q| q.strip_suffix('"')) {
        Some(quoted) => quoted.replace("\\\"", "\"").replace("\\\\", "\\"),
        None => p.to_string(),
    };
    p.strip_prefix(prefix).map(str::to_string)
}

/// `-a,b +c,d @@` (counts left out mean 1).
fn parse_header(at: &str) -> Option<Hunk> {
    let (ranges, _) = at.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let count = |r: &str| -> Option<(usize, usize)> {
        match r.split_once(',') {
            Some((s, n)) => Some((s.parse().ok()?, n.parse().ok()?)),
            None => Some((r.parse().ok()?, 1)),
        }
    };
    let ((_, removed), (start, len)) = (count(old)?, count(new)?);
    Some(Hunk {
        start,
        len,
        removed,
    })
}

fn is_markdown(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// The headings (`#` … `######`, outside fenced code) the stretches are
/// under, each once, in order.
pub fn headings(text: &str, hunks: &[Hunk]) -> Vec<String> {
    let mut under: Vec<Option<String>> = Vec::new();
    let (mut current, mut fenced) = (None::<String>, false);
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
        } else if !fenced && let Some(title) = heading(t) {
            current = Some(title);
        }
        under.push(current.clone());
    }
    let mut found: Vec<String> = Vec::new();
    for h in hunks {
        let line = h.start.max(1);
        let Some(Some(title)) = under.get(line - 1).or(under.last()) else {
            continue;
        };
        if !found.contains(title) {
            found.push(title.clone());
        }
    }
    found
}

/// The title of a Markdown heading line.
fn heading(line: &str) -> Option<String> {
    let level = line.chars().take_while(|c| *c == '#').count();
    let rest = &line[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// `第 3 行、第 10–12 行，在「送话」下`.
pub fn where_text(hunks: &[Hunk], headings: &[String]) -> String {
    let mut parts: Vec<String> = hunks
        .iter()
        .take(MAX_STRETCHES)
        .map(|h| match h.len {
            0 => format!("第 {} 行后删了 {} 行", h.start, h.removed),
            1 => format!("第 {} 行", h.start),
            n => format!("第 {}–{} 行", h.start, h.start + n - 1),
        })
        .collect();
    if hunks.len() > MAX_STRETCHES {
        parts.push(format!("另外 {} 处", hunks.len() - MAX_STRETCHES));
    }
    let mut text = parts.join("、");
    if !headings.is_empty() {
        let names: Vec<String> = headings.iter().map(|h| format!("「{h}」")).collect();
        text.push_str(&format!("，在{}下", names.join("")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_are_read_by_the_new_path() {
        let patch = "diff --git a/f.txt b/f.txt\nindex 1..2 100644\n--- a/f.txt\n+++ b/f.txt\n@@ -3 +3 @@ x\n-a\n+b\n@@ -10,0 +11,2 @@\n+c\n+d\ndiff --git a/g b/g\ndeleted file mode 100644\n--- a/g\n+++ /dev/null\n@@ -1,2 +0,0 @@\n-x\n-y\n";
        let all = parse_hunks(patch);
        assert_eq!(
            all["f.txt"],
            vec![
                Hunk {
                    start: 3,
                    len: 1,
                    removed: 1
                },
                Hunk {
                    start: 11,
                    len: 2,
                    removed: 0
                }
            ]
        );
        assert_eq!(all["g"][0].len, 0);
        assert_eq!(where_text(&all["f.txt"], &[]), "第 3 行、第 11–12 行");
    }

    #[test]
    fn headings_skip_code_and_name_each_once() {
        let text = "# Top\n\n## 送话\nline\n```\n# not a heading\n```\nmore\n## 说什么\nx\n";
        let at = |start| Hunk {
            start,
            len: 1,
            removed: 1,
        };
        assert_eq!(headings(text, &[at(4), at(8)]), vec!["送话"]);
        assert_eq!(headings(text, &[at(4), at(10)]), vec!["送话", "说什么"]);
        assert_eq!(headings(text, &[at(1)]), vec!["Top"]);
        let many: Vec<Hunk> = (1..=6).map(at).collect();
        assert!(where_text(&many, &[]).ends_with("另外 2 处"));
    }

    #[test]
    fn l09_parse_hunks_ignores_diff_body_markers_outside_header() {
        let patch = concat!(
            "diff --git a/f.sql b/f.sql\n",
            "index 1..2 100644\n",
            "--- a/f.sql\n",
            "+++ b/f.sql\n",
            "@@ -1,2 +1,2 @@\n",
            "--- old sql comment\n",
            "+++ new line\n",
            "@@ -20 +20 @@\n",
            "-old\n",
            "+new\n",
        );
        let all = parse_hunks(patch);
        assert_eq!(
            all.get("f.sql"),
            Some(&vec![
                Hunk {
                    start: 1,
                    len: 2,
                    removed: 2
                },
                Hunk {
                    start: 20,
                    len: 1,
                    removed: 1
                },
            ])
        );
    }
}
