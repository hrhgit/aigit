//! One report for both the terminal and the agent. No verdict or automatic action.
use crate::facts::Function;
use crate::search::{self, Caller, Finding, Kind, Lines, Links};
use crate::source::{Project, Skipped};
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::fmt::Write;

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Self::Diverged => "原来相同的判断只改了一处",
            Self::Condition => "重复判断",
            Self::Statements => "连续语句相似",
            Self::Updates => "成组更新相同字段",
        }
    }
}

#[derive(Serialize)]
struct Excerpt {
    line: usize,
    end_line: usize,
    code: String,
}

fn excerpts(f: &Function, spans: &Lines) -> Vec<Excerpt> {
    let lines: Vec<_> = f.code.lines().collect();
    let mut ranges = Vec::<(usize, usize)>::new();
    for &(lo, hi) in spans {
        if let Some((_, last)) = ranges.last_mut()
            && lo <= *last
        {
            *last = hi.max(*last);
        } else {
            ranges.push((lo, hi));
        }
    }
    ranges
        .iter()
        .map(|&(line, end_line)| Excerpt {
            line,
            end_line,
            code: lines[line - f.start..=end_line - f.start]
                .join("\n")
                .trim()
                .to_owned(),
        })
        .collect()
}

#[derive(Serialize)]
struct Site {
    path: String,
    function: String,
    function_line: usize,
    callers: Vec<Caller>,
    changed: Option<bool>,
    evidence: Vec<Excerpt>,
    extra: BTreeSet<String>,
    extra_evidence: Vec<Excerpt>,
    previous: Vec<Excerpt>,
}

#[derive(Serialize)]
struct Row {
    language: &'static str,
    kind: Kind,
    shared: Vec<String>,
    shared_calls: Vec<String>,
    sites: Vec<Site>,
    #[serde(skip)]
    weight: usize,
}

#[derive(Serialize)]
struct Stats {
    files: usize,
    functions: usize,
    changed_functions: Option<usize>,
    groups: usize,
}

#[derive(Serialize)]
pub struct Report {
    ok: bool,
    mode: &'static str,
    language: &'static str,
    languages: Vec<&'static str>,
    base: Option<String>,
    stats: Stats,
    skipped: Vec<Skipped>,
    findings: Vec<Row>,
}

fn row(
    group: Finding,
    language: &'static str,
    functions: &[Function],
    all: bool,
    links: &Links,
) -> Row {
    let mut sites = Vec::new();
    let mut common: Option<BTreeSet<usize>> = None;
    for (id, mut detail) in group.sites {
        let f = &functions[id];
        let calls: BTreeSet<_> = links.outgoing[id]
            .iter()
            .filter_map(|(&target, lines)| {
                detail
                    .spans
                    .iter()
                    .any(|&(lo, hi)| lines.range(lo..=hi).next().is_some())
                    .then_some(target)
            })
            .collect();
        if let Some(names) = &mut common {
            names.retain(|k| calls.contains(k));
        } else {
            common = Some(calls)
        }
        let previous = f
            .previous
            .as_ref()
            .map(|old| excerpts(old, &detail.previous))
            .unwrap_or_default();
        detail
            .extra_spans
            .retain(|span| !detail.spans.contains(span));
        sites.push(Site {
            path: f.path.clone(),
            function: f.name.clone(),
            function_line: f.start,
            callers: if group.kind == Kind::Condition {
                links.incoming[id].clone()
            } else {
                Vec::new()
            },
            changed: (!all).then_some(detail.changed),
            evidence: excerpts(f, &detail.spans),
            extra: detail.extra,
            extra_evidence: excerpts(f, &detail.extra_spans),
            previous,
        });
    }
    sites.sort_by_key(|s| Reverse(s.changed));
    Row {
        language,
        kind: group.kind,
        shared: group.shared,
        shared_calls: common
            .unwrap_or_default()
            .into_iter()
            .map(|id| functions[id].name.clone())
            .collect(),
        sites,
        weight: group.weight,
    }
}

pub fn report(project: Project) -> Report {
    let languages: Vec<_> = project.batches.keys().map(|l| l.as_str()).collect();
    let mut findings = Vec::new();
    for (family, functions) in &project.batches {
        let groups = search::find(functions, project.all);
        if groups.is_empty() {
            continue;
        }
        let links = Links::new(functions);
        findings.extend(
            groups
                .into_iter()
                .map(|g| row(g, family.as_str(), functions, project.all, &links)),
        );
    }
    findings.sort_by_key(|r| {
        (
            r.kind,
            Reverse(r.weight),
            Reverse(r.sites.iter().any(|s| !s.callers.is_empty())),
            Reverse(r.shared_calls.len()),
            Reverse(r.sites.len()),
        )
    });
    let stats = Stats {
        files: project.files,
        functions: project.batches.values().map(Vec::len).sum(),
        changed_functions: (!project.all).then(|| {
            project
                .batches
                .values()
                .flatten()
                .filter(|f| f.changed)
                .count()
        }),
        groups: findings.len(),
    };
    Report {
        ok: true,
        mode: if project.all { "all" } else { "changes" },
        language: match languages.as_slice() {
            [] => "none",
            [name] => name,
            _ => "mixed",
        },
        languages,
        base: project.base,
        stats,
        skipped: project.skipped,
        findings,
    }
}

impl Report {
    pub fn render(&self) -> String {
        let scope = match self.stats.changed_functions {
            Some(n) => format!("本次改动 {n} 个函数"),
            None => "全仓".to_owned(),
        };
        let title = if self.languages.is_empty() {
            "代码".to_owned()
        } else {
            self.languages.join(" / ")
        };
        let mut out = format!(
            "{title} 审查 · {scope} · 已读 {} 个文件 · {} 组待核对",
            self.stats.files, self.stats.groups
        );
        if let Some(base) = &self.base {
            let _ = write!(out, " · 比较起点 {}", aigit_plugin_kit::short_id(base));
        }
        for f in &self.skipped {
            let _ = write!(
                out,
                "\n未分析 {} ({}, {})",
                f.path,
                f.version,
                f.reason.as_str()
            );
        }
        for (i, row) in self.findings.iter().enumerate() {
            let _ = write!(out, "\n\n{}. {}", i + 1, row.kind.title());
            if self.languages.len() > 1 {
                let _ = write!(out, " [{}]", row.language);
            }
            if !row.shared.is_empty() {
                let _ = write!(out, "    {}", row.shared.join("  "));
            }
            if !row.shared_calls.is_empty() {
                let _ = write!(out, "\n   可能共同调用 {}", row.shared_calls.join("、"));
            }
            for site in &row.sites {
                let mark = if site.changed == Some(true) {
                    "改动 "
                } else {
                    ""
                };
                let _ = write!(
                    out,
                    "\n   {mark}{}:{}  {}",
                    site.path, site.evidence[0].line, site.function
                );
                if !site.extra.is_empty() {
                    let _ = write!(
                        out,
                        "    另有 {}",
                        site.extra.iter().cloned().collect::<Vec<_>>().join("  ")
                    );
                }
                for caller in &site.callers {
                    let _ = write!(
                        out,
                        "\n       可能的调用处 {}:{}  {}",
                        caller.path, caller.line, caller.function
                    );
                }
                for (prefix, spans) in [
                    ("原 ", &site.previous),
                    ("", &site.evidence),
                    ("另 ", &site.extra_evidence),
                ] {
                    for span in spans {
                        for (offset, s) in span.code.lines().enumerate() {
                            let _ = write!(out, "\n       {prefix}{}  {s}", span.line + offset);
                        }
                    }
                }
            }
        }
        out
    }
}
