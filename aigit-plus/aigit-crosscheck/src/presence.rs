//! 判断被删名字在删除方最新一版树里是否仍存在（按同语言与作用域核对，避免跨语言或无关包遮蔽）。

use crate::Result;
use crate::code;
use crate::git::Repo;
use crate::names::{DeletedDef, DeletedScope, RemovedName};
use crate::resolve::{DefInfo, LangKey, PackageMap, RefInfo, lang_key, ref_matches_def};
use aigit_graph::Graph;
use std::collections::{HashMap, HashSet};

/// 判断被删的 `name` 在删除方最新一版 `tip` 里对 `usage` 而言是否仍然存在：
/// - 图定义：同语言树里仍有与 `usage` 相容的定义、或本次改动把它挪到了同包的另一个文件里、
///   或仍有与被删定义相容的残留引用（排除 `ignore_lines` 中主干新写行）、或同语言解析失败文件里仍有它；
/// - 文本文件：同语言非图文件里仍有它（排除 `ignore_lines`）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn is_still_present(
    repo: &Repo,
    pkgs: &PackageMap,
    base: &Graph,
    tip: &Graph,
    tip_commit: &str,
    removed: &RemovedName,
    name: &str,
    usage: &RefInfo<'_>,
    ignore_lines: Option<&HashSet<(&str, &str)>>,
) -> Result<bool> {
    match &removed.scope {
        DeletedScope::GraphDefs(defs) => {
            if has_live_def(pkgs, base, tip, &removed.lang, defs, name, usage) {
                return Ok(true);
            }
            if has_compatible_tip_ref(
                repo,
                pkgs,
                base,
                tip,
                tip_commit,
                &removed.lang,
                defs,
                name,
                usage,
                ignore_lines,
            )? {
                return Ok(true);
            }
            if tip
                .unknown_files()
                .iter()
                .any(|f| lang_key(&f.path) == removed.lang)
                && has_text_match_outside(repo, tip, tip_commit, &removed.lang, name, ignore_lines)?
            {
                return Ok(true);
            }
            Ok(false)
        }
        DeletedScope::TextOnly => {
            if matches!(removed.lang, LangKey::Graph(_))
                && tip
                    .defs_of(name)
                    .iter()
                    .any(|d| lang_key(&d.path) == removed.lang)
            {
                return Ok(true);
            }
            has_text_match_outside(repo, tip, tip_commit, &removed.lang, name, ignore_lines)
        }
    }
}

/// 同语言树里是否仍有与 `usage` 相容的定义，或本次改动把被删定义挪到了同包别的文件里。
fn has_live_def(
    pkgs: &PackageMap,
    base: &Graph,
    tip: &Graph,
    lang: &LangKey,
    defs: &[DeletedDef],
    name: &str,
    usage: &RefInfo<'_>,
) -> bool {
    let base_defs = base.defs_of(name);
    tip.defs_of(name).into_iter().any(|d| {
        if lang_key(&d.path) != *lang {
            return false;
        }
        let info = DefInfo {
            name,
            path: &d.path,
            kind: d.kind,
            signature: &d.signature,
            container: d.container.as_deref(),
        };
        if ref_matches_def(pkgs, tip, &info, usage) {
            return true;
        }
        // 同一次改动里把定义从一个文件挪到同包另一个文件：新位置在 base 里原本没有此定义。
        let added_in_change = !base_defs
            .iter()
            .any(|b| b.path == d.path && b.kind == d.kind && b.container == d.container);
        added_in_change
            && defs.iter().any(|del| {
                del.kind == d.kind && pkgs.package_of(&del.path) == pkgs.package_of(&d.path)
            })
    })
}

#[allow(clippy::too_many_arguments)]
fn has_compatible_tip_ref(
    repo: &Repo,
    pkgs: &PackageMap,
    base: &Graph,
    tip: &Graph,
    tip_commit: &str,
    lang: &LangKey,
    defs: &[DeletedDef],
    name: &str,
    usage: &RefInfo<'_>,
    ignore_lines: Option<&HashSet<(&str, &str)>>,
) -> Result<bool> {
    let matched_defs: Vec<&DeletedDef> = defs
        .iter()
        .filter(|d| {
            ref_matches_def(
                pkgs,
                base,
                &DefInfo {
                    name,
                    path: &d.path,
                    kind: d.kind,
                    signature: &d.signature,
                    container: d.container.as_deref(),
                },
                usage,
            )
        })
        .collect();
    let cand_refs: Vec<_> = tip
        .refs_of(name)
        .into_iter()
        .filter(|r| {
            lang_key(&r.path) == *lang
                && matched_defs.iter().any(|d| {
                    ref_matches_def(
                        pkgs,
                        base,
                        &DefInfo {
                            name,
                            path: &d.path,
                            kind: d.kind,
                            signature: &d.signature,
                            container: d.container.as_deref(),
                        },
                        &RefInfo {
                            path: &r.path,
                            kind: Some(r.kind),
                            form: r.form,
                            qualifier: r.qualifier.as_deref(),
                        },
                    )
                })
        })
        .collect();
    if cand_refs.is_empty() {
        return Ok(false);
    }
    let Some(ignored) = ignore_lines else {
        return Ok(true);
    };
    let mut paths: Vec<String> = cand_refs.iter().map(|r| r.path.clone()).collect();
    paths.sort();
    paths.dedup();
    let contents: HashMap<String, String> =
        repo.read_files(tip_commit, &paths)?.into_iter().collect();
    for r in cand_refs {
        let Some(body) = contents.get(&r.path) else {
            continue;
        };
        let lines: Vec<&str> = body.lines().collect();
        for no in r.lines {
            let text = lines
                .get(no.saturating_sub(1) as usize)
                .copied()
                .unwrap_or("");
            let text = text.strip_suffix('\r').unwrap_or(text);
            if !ignored.contains(&(r.path.as_str(), text)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn has_text_match_outside(
    repo: &Repo,
    tip: &Graph,
    tip_commit: &str,
    lang: &LangKey,
    name: &str,
    ignore_lines: Option<&HashSet<(&str, &str)>>,
) -> Result<bool> {
    for (path, text) in code::text_lines_in_lang(repo, tip, tip_commit, lang, name)? {
        let on_ignored =
            ignore_lines.is_some_and(|ls| ls.contains(&(path.as_str(), text.as_str())));
        if !on_ignored {
            return Ok(true);
        }
    }
    Ok(false)
}
