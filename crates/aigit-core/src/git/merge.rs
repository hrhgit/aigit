//! Three-way tree merge and git version probing for older git fallbacks.
use super::exec::names;
use super::{Git, Ident};
use crate::error::{Error, Result, err};
use std::sync::OnceLock;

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

impl Git {
    /// Three-way merge of trees: the one merge the kernel knows.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merge> {
        let common = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
        ];
        // How a file is merged (merge=union, say) is what the .gitattributes
        // of the side merged in says, and not what those of the directory the
        // command runs in say: the same three trees give the same result
        // wherever they are merged, and that result is remembered.
        let attrs = format!("--attr-source={theirs}");
        let told = version(self)? >= (2, 40);
        let mut args: Vec<&str> = if told { vec![attrs.as_str()] } else { vec![] };
        args.extend(common);
        let mb;
        let (o, t);
        if version(self)? >= (2, 45) {
            mb = format!("--merge-base={base}");
            args.extend([mb.as_str(), ours, theirs]);
        } else {
            // Older git merges commits only: wrap the three trees in throwaway commits.
            let b = self.synthetic(base, None)?;
            o = self.synthetic(ours, Some(&b))?;
            t = self.synthetic(theirs, Some(&b))?;
            args.extend([o.as_str(), t.as_str()]);
        }
        let out = if told {
            self.exec(&args, &[], None)?
        } else {
            // Git before 2.40 cannot be told where to read them. Run inside
            // the git directory it has no work tree, so it reads none but
            // info/attributes, which is the same from wherever it is run.
            self.at(&self.common).exec(&args, &[], None)?
        };
        if out.code != 0 && out.code != 1 {
            return err("git", format!("合并失败：{}", out.stderr.trim()));
        }
        names(&out)?;
        let mut parts = out.stdout.split('\0').filter(|p| !p.is_empty());
        let tree = parts
            .next()
            .map(|t| t.trim().to_string())
            .ok_or_else(|| Error::new("git", "合并没有输出"))?;
        let mut conflicts: Vec<String> = parts.map(str::to_string).collect();
        conflicts.sort();
        conflicts.dedup();
        if out.code == 1 && conflicts.is_empty() {
            return err("git", "合并报告冲突但没有给出文件");
        }
        Ok(Merge { tree, conflicts })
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

/// The version of the git program, as (major, minor). Two things are done
/// another way for an older git, in this file, and go when the newer git
/// can be asked for everywhere (`merge3`): before 2.45, `merge-tree
/// --merge-base` does not take plain trees; before 2.40, there is no
/// `--attr-source`.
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
