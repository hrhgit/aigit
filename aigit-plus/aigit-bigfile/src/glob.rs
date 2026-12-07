//! 路径通配，照 `.gitignore` 的写法：
//!
//! - 不含 `/` 的（`*.md`、`Cargo.lock`）比文件名，哪一层都算。
//! - 含 `/` 的从仓库顶层比整条路径；`*`、`?` 不跨 `/`，`**` 跨任意层。
//! - 以 `/` 结尾、或者正好是一个目录的，管这个目录下的全部文件。

/// `path`（仓库里的相对路径，用 `/` 分隔）是否被 `pattern` 管到。
pub fn matches(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim().trim_start_matches("./");
    if pat.is_empty() {
        return false;
    }
    let dir_only = pat.ends_with('/');
    let pat = pat.trim_end_matches('/');
    let name_only = !pat.contains('/');
    let pat = pat.trim_start_matches('/');
    if pat.is_empty() {
        return false;
    }
    let pat_segs: Vec<&str> = pat.split('/').collect();
    let path_segs: Vec<&str> = path.split('/').collect();
    if name_only {
        // 只比名字：任何一层的名字对上，这个文件或这个目录下的都算。
        let last = path_segs.len() - 1;
        return path_segs
            .iter()
            .enumerate()
            .any(|(i, seg)| segment(pat, seg) && (i < last || !dir_only));
    }
    // 整条路径，或者它的某个上级目录对上。
    (1..=path_segs.len()).any(|n| {
        let whole = n == path_segs.len();
        (!whole || !dir_only) && segments(&pat_segs, &path_segs[..n])
    })
}

/// 有一条管到就算。
pub fn matches_any(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| matches(p, path))
}

fn segments(pat: &[&str], path: &[&str]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|skip| segments(rest, &path[skip..])),
        Some((first, rest)) => match path.split_first() {
            Some((seg, more)) => segment(first, seg) && segments(rest, more),
            None => false,
        },
    }
}

/// 一段里的 `*`、`?`。
fn segment(pat: &str, name: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let s: Vec<char> = name.chars().collect();
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, si));
            pi += 1;
        } else if let Some((sp, ss)) = star {
            pi = sp + 1;
            si = ss + 1;
            star = Some((sp, ss + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn names_paths_and_dirs() {
        assert!(matches("*.md", "README.md"));
        assert!(matches("*.md", "docs/plus/bigfile.md"));
        assert!(!matches("*.md", "docs/a.rs"));
        assert!(matches("Cargo.lock", "sub/Cargo.lock"));
        assert!(matches("gen/", "gen/a/b.rs"));
        assert!(matches("gen", "gen/a.rs"));
        assert!(!matches("gen/", "gen"));
        assert!(matches("src/*.rs", "src/a.rs"));
        assert!(!matches("src/*.rs", "src/x/a.rs"));
        assert!(!matches("src/*.rs", "lib/src/a.rs"));
        assert!(matches("src/**/*.rs", "src/x/y/a.rs"));
        assert!(matches("**/data/*.json", "a/b/data/x.json"));
        assert!(matches("/top.txt", "top.txt"));
        assert!(matches("a?c.txt", "abc.txt"));
        assert!(!matches("", "a"));
    }
}
