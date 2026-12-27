//! Three-way tree merges by `git merge-tree`: batched on `--stdin` when
//! there are several merges in a group, and one command when there is one.
//! Older git (before 2.45) is handled here, in one place (`version`).
use super::exec::{Out, names};
use super::{Git, Ident};
use crate::error::{Error, Result, err};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// At most this many gits merge side by side for one refresh.
const MAX_JOBS: usize = 16;
/// Fewer merges than this per git are not worth another git.
const MIN_SHARE: usize = 16;
const BATCH_ARGS: [&str; 6] = [
    "merge-tree",
    "--write-tree",
    "--name-only",
    "--no-messages",
    "--stdin",
    "-z",
];

/// Result of a three-way merge of trees. With conflicts, `tree` holds conflict markers.
#[derive(Clone, Debug)]
pub struct Merge {
    pub tree: String,
    pub conflicts: Vec<String>,
}

impl Merge {
    pub fn clean(&self) -> bool {
        self.conflicts.is_empty()
    }
}

/// One merge to work out: three trees, and the tree whose `.gitattributes`
/// say how files are merged.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MergeAsk {
    pub base: String,
    pub ours: String,
    pub theirs: String,
    /// Normally `theirs`. Another tree with exactly the same `.gitattributes`
    /// files gives the same merge, and lets more merges share one git.
    pub attrs: String,
}

impl MergeAsk {
    pub fn new(base: &str, ours: &str, theirs: &str) -> MergeAsk {
        MergeAsk {
            base: base.to_string(),
            ours: ours.to_string(),
            theirs: theirs.to_string(),
            attrs: theirs.to_string(),
        }
    }
}

fn copy(e: &Error) -> Error {
    Error::new(e.code, e.message.clone())
}

impl Git {
    /// Three-way merges of trees. How a file is merged
    /// (merge=union, say) is what the `.gitattributes` of the side merged in
    /// say, and not those of the directory the command runs in: the same
    /// three trees give the same result wherever they are merged, and that
    /// result is remembered. `--attr-source` is an option of the whole git,
    /// so one git is started per tree it names.
    pub fn merge_many(&self, asks: &[MergeAsk]) -> Vec<Result<Merge>> {
        let trees = match version(self) {
            Ok(trees) => trees,
            Err(e) => return asks.iter().map(|_| Err(copy(&e))).collect(),
        };
        let mut groups: Vec<(&str, Vec<usize>)> = vec![];
        let mut at: HashMap<&str, usize> = HashMap::new();
        for (i, a) in asks.iter().enumerate() {
            let attrs = a.attrs.as_str();
            let g = *at.entry(attrs).or_insert_with(|| {
                groups.push((attrs, vec![]));
                groups.len() - 1
            });
            groups[g].1.push(i);
        }
        let mut out: Vec<Option<Result<Merge>>> = asks.iter().map(|_| None).collect();
        for (attrs, idx) in groups {
            let group: Vec<&MergeAsk> = idx.iter().map(|&i| &asks[i]).collect();
            let attr = format!("--attr-source={attrs}");
            let results = self.merge_group(trees, &attr, &group);
            for (i, r) in idx.into_iter().zip(results) {
                out[i] = Some(r);
            }
        }
        out.into_iter()
            .zip(asks)
            .map(|(r, ask)| {
                r.unwrap_or_else(|| err("git", "合并没有结果"))
                    .and_then(|merged| self.verify_drivers(ask, merged))
            })
            .collect()
    }

    /// The merges of one group: split over up to `MAX_JOBS` gits running
    /// side by side, each taking a share on its standard input. A large file
    /// costs git some milliseconds per merge, and a refresh can ask hundreds
    /// (docs/core/merge-check.md).
    fn merge_group(&self, trees: bool, attr: &str, group: &[&MergeAsk]) -> Vec<Result<Merge>> {
        let one_by_one = |chunk: &[&MergeAsk]| {
            chunk
                .iter()
                .map(|a| self.merge_one(trees, attr, a))
                .collect()
        };
        if group.len() < 2 {
            return one_by_one(group);
        }
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let jobs = cores
            .min(MAX_JOBS)
            .min(group.len().div_ceil(MIN_SHARE))
            .max(1);
        let chunks: Vec<&[&MergeAsk]> = group.chunks(group.len().div_ceil(jobs)).collect();
        let mut args = Vec::with_capacity(1 + BATCH_ARGS.len());
        args.push(attr);
        args.extend(BATCH_ARGS);
        let (mut runs, mut which) = (vec![], vec![]);
        for (k, chunk) in chunks.iter().enumerate() {
            if let Ok(input) = self.batch_input(trees, chunk) {
                runs.push((args.clone(), input.into_bytes()));
                which.push(k);
            }
        }
        let mut outs: Vec<Option<Out>> = chunks.iter().map(|_| None).collect();
        for (k, out) in which
            .into_iter()
            .zip(self.at(&self.common).exec_many(&runs))
        {
            outs[k] = out.ok();
        }
        // One that cannot be merged stops a whole batch: then each of it
        // is asked on its own, so only that one fails.
        chunks
            .iter()
            .zip(outs)
            .flat_map(|(chunk, out)| {
                out.and_then(|out| self.read_batch(trees, attr, chunk, out).ok())
                    .unwrap_or_else(|| one_by_one(chunk))
            })
            .collect()
    }

    /// The standard input of one `git merge-tree --stdin` for `asks`.
    fn batch_input<'a>(&self, trees: bool, asks: &[&'a MergeAsk]) -> Result<String> {
        let mut commits: HashMap<&'a str, String> = HashMap::new();
        let mut input = String::new();
        for a in asks {
            if trees {
                let _ = writeln!(input, "{} -- {} {}", a.base, a.ours, a.theirs);
                continue;
            }
            // Before 2.45 the base and sides must be commits.
            let mut commit = |tree: &'a str| -> Result<String> {
                if let Some(c) = commits.get(tree) {
                    return Ok(c.clone());
                }
                let c = self.synthetic(tree, None)?;
                commits.insert(tree, c.clone());
                Ok(c)
            };
            let b = commit(&a.base)?;
            let o = commit(&a.ours)?;
            let t = commit(&a.theirs)?;
            let _ = writeln!(input, "{b} -- {o} {t}");
        }
        Ok(input)
    }

    /// What one `git merge-tree --stdin` answered for `asks`.
    fn read_batch(
        &self,
        trees: bool,
        attr: &str,
        asks: &[&MergeAsk],
        out: Out,
    ) -> Result<Vec<Result<Merge>>> {
        if out.code != 0 {
            return err("git", format!("合并失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        // Per merge: status (1 clean, 0 conflicts), tree, the conflicted
        // files, and an empty field.
        let mut fields = out.stdout.split('\0');
        let mut results = vec![];
        for a in asks {
            let (Some(status), Some(tree)) = (fields.next(), fields.next()) else {
                return err("git", "合并输出不完整");
            };
            let mut conflicts = vec![];
            loop {
                match fields.next() {
                    Some("") => break,
                    Some(path) => conflicts.push(path.to_string()),
                    None => return err("git", "合并输出不完整"),
                }
            }
            conflicts.sort();
            conflicts.dedup();
            results.push(match status {
                "0" if conflicts.is_empty() => self.explain(trees, attr, a),
                "0" | "1" => Ok(Merge {
                    tree: tree.to_string(),
                    conflicts,
                }),
                _ => return err("git", "合并输出看不懂"),
            });
        }
        Ok(results)
    }

    /// One merge, given on the command line.
    fn merge_one(&self, trees: bool, attr: &str, ask: &MergeAsk) -> Result<Merge> {
        let out = self.merge_command(trees, attr, ask, false)?;
        let mut fields = out.stdout.split('\0').filter(|p| !p.is_empty());
        let tree = fields
            .next()
            .map(|t| t.trim().to_string())
            .ok_or_else(|| Error::new("git", "合并没有输出"))?;
        let mut conflicts: Vec<String> = fields.map(str::to_string).collect();
        conflicts.sort();
        conflicts.dedup();
        if out.code == 1 && conflicts.is_empty() {
            return self.explain(trees, attr, ask);
        }
        Ok(Merge { tree, conflicts })
    }

    /// A merge git says conflicts with no file in conflict (a directory
    /// renamed to several places, say): it conflicts all the same, and
    /// where is what git's messages name. Asked again with them.
    fn explain(&self, trees: bool, attr: &str, ask: &MergeAsk) -> Result<Merge> {
        let out = self.merge_command(trees, attr, ask, true)?;
        let mut fields = out.stdout.split('\0');
        let tree = fields.next().unwrap_or_default().trim().to_string();
        let mut files: Vec<String> = vec![];
        for f in fields.by_ref() {
            if f.is_empty() {
                break;
            }
            files.push(f.to_string());
        }
        // Then messages: how many paths, the paths, a type, the text.
        let (mut conflicting, mut any) = (vec![], vec![]);
        while let Some(count) = fields.next().filter(|c| !c.is_empty()) {
            let n: usize = count.parse().unwrap_or(0);
            let paths: Vec<String> = fields.by_ref().take(n).map(str::to_string).collect();
            let kind = fields.next().unwrap_or_default();
            let _text = fields.next();
            if kind.starts_with("CONFLICT") {
                conflicting.extend(paths.iter().cloned());
            }
            any.extend(paths);
        }
        let mut conflicts = [files, conflicting, any]
            .into_iter()
            .find(|p| !p.is_empty())
            // Nothing named: the whole tree.
            .unwrap_or_else(|| vec![".".to_string()]);
        conflicts.sort();
        conflicts.dedup();
        Ok(Merge { tree, conflicts })
    }

    /// `git merge-tree` for one merge, `attr` (`--attr-source=<tree>`) saying
    /// whose `.gitattributes` count. Run in the shared git directory, so a
    /// relative path in the configuration means the same each time (`policy.rs`).
    fn merge_command(
        &self,
        trees: bool,
        attr: &str,
        ask: &MergeAsk,
        messages: bool,
    ) -> Result<Out> {
        let mut args = vec![attr, "merge-tree", "--write-tree", "--name-only", "-z"];
        if !messages {
            args.push("--no-messages");
        }
        let mb;
        let (o, t);
        if trees {
            mb = format!("--merge-base={}", ask.base);
            args.extend([mb.as_str(), ask.ours.as_str(), ask.theirs.as_str()]);
        } else {
            // Older git (before 2.45) merges commits only: wrap the three trees in
            // throwaway commits, the base the parent of both sides.
            let b = self.synthetic(&ask.base, None)?;
            o = self.synthetic(&ask.ours, Some(&b))?;
            t = self.synthetic(&ask.theirs, Some(&b))?;
            args.extend([o.as_str(), t.as_str()]);
        }
        let out = self.at(&self.common).exec(&args, &[], None)?;
        if out.code != 0 && out.code != 1 {
            return err("git", format!("合并失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        Ok(out)
    }

    fn synthetic(&self, tree: &str, parent: Option<&str>) -> Result<String> {
        let who = Ident {
            name: "aigit".into(),
            email: "aigit@aigit.local".into(),
        };
        let parents: Vec<&str> = parent.into_iter().collect();
        self.commit_tree(tree, &parents, "aigit merge input\n", &who, 1_000_000_000)
    }
}

/// Check the git version (minimum 2.43) and return whether `merge-tree`
/// accepts plain trees directly (git 2.45+). Older git is handled in this
/// file, and the fallback goes when the minimum requirement is raised to 2.45:
/// - before 2.45 the base and sides must be commits: throwaway commits are
///   made for the trees (`batch_input`, `merge_command`).
fn version(git: &Git) -> Result<bool> {
    static TREES: OnceLock<bool> = OnceLock::new();
    if let Some(&trees) = TREES.get() {
        return Ok(trees);
    }
    // Test hook: behave as with that version.
    let text = match std::env::var("AIGIT_TEST_GIT_VERSION") {
        Ok(text) => text,
        Err(_) => git.run(&["version"])?,
    };
    let trees = check_version(&text)?;
    Ok(*TREES.get_or_init(|| trees))
}

fn check_version(text: &str) -> Result<bool> {
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    let v = (nums.next().unwrap_or(0), nums.next().unwrap_or(0));
    if v < (2, 43) {
        return err("git", format!("需要 git 2.43 以上，现在是 {text}"));
    }
    Ok(v >= (2, 45))
}

#[cfg(test)]
mod tests {
    use super::check_version;

    #[test]
    fn version_checks_minimum_and_trees_threshold() {
        for old in ["2.42", "git version 2.42.4"] {
            let err = check_version(old).unwrap_err();
            assert_eq!(err.code, "git");
            assert_eq!(err.message, format!("需要 git 2.43 以上，现在是 {old}"));
        }
        assert!(!check_version("2.43").unwrap());
        assert!(!check_version("git version 2.43.0").unwrap());
        assert!(!check_version("git version 2.44.3").unwrap());
        assert!(check_version("2.45.0").unwrap());
        assert!(check_version("git version 2.56.1").unwrap());
        assert!(check_version("git version 3.0.0").unwrap());
    }
}
