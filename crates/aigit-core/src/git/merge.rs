//! Three-way tree merges by `git merge-tree`: many in one git where git can
//! (`--stdin`), one at a time where it cannot. Older git is handled here, in
//! one place (`version`).
use super::exec::{Out, names};
use super::{Git, Ident};
use crate::error::{Error, Result, err};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::OnceLock;

/// `merge-tree --stdin` with a merge base on each line (`<base> -- <a> <b>`).
const STDIN: (u32, u32) = (2, 40);
/// `git --attr-source` that `merge-tree` can use without crashing.
const ATTR_SOURCE: (u32, u32) = (2, 43);
/// A merge base and sides that are plain trees, not commits.
const TREES: (u32, u32) = (2, 45);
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
    /// Three-way merge of trees: the one merge the kernel knows.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        let ask = MergeAsk::new(base, ours, theirs);
        let mut answers = self.merge_many(std::slice::from_ref(&ask));
        answers.pop().unwrap_or_else(|| err("git", "合并没有结果"))
    }

    /// Many merges, each answered as `merge3` would. How a file is merged
    /// (merge=union, say) is what the `.gitattributes` of the side merged in
    /// say, and not those of the directory the command runs in: the same
    /// three trees give the same result wherever they are merged, and that
    /// result is remembered. `--attr-source` is an option of the whole git,
    /// so one git is started per tree it names.
    pub fn merge_many(&self, asks: &[MergeAsk]) -> Vec<Result<Merge>> {
        let v = match version(self) {
            Ok(v) => v,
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
            let results = match self.attrs_args(v, attrs) {
                Ok((pre, _file)) => self.merge_group(v, &pre, &group),
                Err(e) => group.iter().map(|_| Err(copy(&e))).collect(),
            };
            for (i, r) in idx.into_iter().zip(results) {
                out[i] = Some(r);
            }
        }
        out.into_iter()
            .map(|r| r.unwrap_or_else(|| err("git", "合并没有结果")))
            .collect()
    }

    /// The merges of one group: split over up to `MAX_JOBS` gits running
    /// side by side, each taking a share on its standard input (one git per
    /// merge before 2.40). A large file costs git some milliseconds per
    /// merge, and a refresh can ask hundreds (docs/core/merge-check.md).
    fn merge_group(
        &self,
        v: (u32, u32),
        pre: &[String],
        group: &[&MergeAsk],
    ) -> Vec<Result<Merge>> {
        let one_by_one =
            |chunk: &[&MergeAsk]| chunk.iter().map(|a| self.merge_one(v, pre, a)).collect();
        if v < STDIN || group.len() < 2 {
            return one_by_one(group);
        }
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let jobs = cores
            .min(MAX_JOBS)
            .min(group.len().div_ceil(MIN_SHARE))
            .max(1);
        let chunks: Vec<&[&MergeAsk]> = group.chunks(group.len().div_ceil(jobs)).collect();
        let mut args: Vec<&str> = pre.iter().map(String::as_str).collect();
        args.extend(BATCH_ARGS);
        let (mut runs, mut which) = (vec![], vec![]);
        for (k, chunk) in chunks.iter().enumerate() {
            if let Ok(input) = self.batch_input(v, chunk) {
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
                out.and_then(|out| self.read_batch(v, pre, chunk, out).ok())
                    .unwrap_or_else(|| one_by_one(chunk))
            })
            .collect()
    }

    /// How git is told whose `.gitattributes` count: `--attr-source`, or
    /// before 2.43 an attributes file standing for them (`merge_old.rs`),
    /// kept until the merges are done.
    fn attrs_args(
        &self,
        v: (u32, u32),
        attrs: &str,
    ) -> Result<(Vec<String>, Option<super::merge_old::AttrsFile>)> {
        if v >= ATTR_SOURCE {
            return Ok((vec![format!("--attr-source={attrs}")], None));
        }
        Ok(match self.attrs_file_for(attrs)? {
            Some(file) => {
                let arg = format!("core.attributesFile={}", file.path().display());
                (vec!["-c".into(), arg], Some(file))
            }
            None => (vec![], None),
        })
    }

    /// The standard input of one `git merge-tree --stdin` for `asks`.
    fn batch_input(&self, v: (u32, u32), asks: &[&MergeAsk]) -> Result<String> {
        let mut commits: HashMap<&str, String> = HashMap::new();
        let mut input = String::new();
        for a in asks {
            let name = |tree: &'_ str| -> Result<String> {
                if v >= TREES {
                    return Ok(tree.to_string());
                }
                // Before 2.45 the base and sides must be commits.
                if let Some(c) = commits.get(tree) {
                    return Ok(c.clone());
                }
                self.synthetic(tree, None)
            };
            let (b, o, t) = (name(&a.base)?, name(&a.ours)?, name(&a.theirs)?);
            for (tree, c) in [(&a.base, &b), (&a.ours, &o), (&a.theirs, &t)] {
                commits.insert(tree.as_str(), c.clone());
            }
            let _ = writeln!(input, "{b} -- {o} {t}");
        }
        Ok(input)
    }

    /// What one `git merge-tree --stdin` answered for `asks`.
    fn read_batch(
        &self,
        v: (u32, u32),
        pre: &[String],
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
                "1" => Ok(Merge {
                    tree: tree.to_string(),
                    conflicts,
                }),
                "0" if conflicts.is_empty() => self.explain(v, pre, a),
                "0" => Ok(Merge {
                    tree: tree.to_string(),
                    conflicts,
                }),
                _ => return err("git", "合并输出看不懂"),
            });
        }
        Ok(results)
    }

    /// One merge, given on the command line.
    fn merge_one(&self, v: (u32, u32), pre: &[String], ask: &MergeAsk) -> Result<Merge> {
        let out = self.merge_command(v, pre, ask, false)?;
        let mut fields = out.stdout.split('\0').filter(|p| !p.is_empty());
        let tree = fields
            .next()
            .map(|t| t.trim().to_string())
            .ok_or_else(|| Error::new("git", "合并没有输出"))?;
        let mut conflicts: Vec<String> = fields.map(str::to_string).collect();
        conflicts.sort();
        conflicts.dedup();
        if out.code == 1 && conflicts.is_empty() {
            return self.explain(v, pre, ask);
        }
        Ok(Merge { tree, conflicts })
    }

    /// A merge git says conflicts with no file in conflict (a directory
    /// renamed to several places, say): it conflicts all the same, and
    /// where is what git's messages name. Asked again with them.
    fn explain(&self, v: (u32, u32), pre: &[String], ask: &MergeAsk) -> Result<Merge> {
        let out = self.merge_command(v, pre, ask, true)?;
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

    /// `git merge-tree` for one merge, `pre` saying whose `.gitattributes`
    /// count (`attrs_args`). Run in the shared git directory, so a relative
    /// path in the configuration means the same each time (`policy.rs`).
    fn merge_command(
        &self,
        v: (u32, u32),
        pre: &[String],
        ask: &MergeAsk,
        messages: bool,
    ) -> Result<Out> {
        let mut args: Vec<&str> = pre.iter().map(String::as_str).collect();
        args.extend(["merge-tree", "--write-tree", "--name-only", "-z"]);
        if !messages {
            args.push("--no-messages");
        }
        let mb;
        let (o, t);
        if v >= TREES {
            mb = format!("--merge-base={}", ask.base);
            args.extend([mb.as_str(), ask.ours.as_str(), ask.theirs.as_str()]);
        } else {
            // Older git merges commits only: wrap the three trees in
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

/// The version of the git program, as (major, minor). Merges are done
/// another way for an older git, all in this file, and those ways go when
/// the newer git can be asked for everywhere:
/// - before 2.40 there is no `merge-tree --stdin` taking a merge base: one
///   git per merge (`merge_many`);
/// - before 2.43 there is no `--attr-source` that `merge-tree` can use (it
///   came with 2.41 and crashed until 2.43): the tree's `.gitattributes` are
///   handed over as an attributes file (`merge_old.rs`);
/// - before 2.45 the base and sides must be commits: throwaway commits are
///   made for the trees (`merge_batch`, `merge_command`).
fn version(git: &Git) -> Result<(u32, u32)> {
    static VERSION: OnceLock<(u32, u32)> = OnceLock::new();
    if let Some(v) = VERSION.get() {
        return Ok(*v);
    }
    // Test hook: behave as with that version.
    let text = match std::env::var("AIGIT_TEST_GIT_VERSION") {
        Ok(text) => text,
        Err(_) => git.run(&["version"])?,
    };
    let mut nums = text
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse::<u32>().unwrap_or(0));
    let v = (nums.next().unwrap_or(0), nums.next().unwrap_or(0));
    if v < (2, 38) {
        return err("git", format!("需要 git 2.38 以上，现在是 {text}"));
    }
    Ok(*VERSION.get_or_init(|| v))
}
