//! Shell command parsing for Signal 3 (verification commands) and per-scope
//! failure tracking (M-18).
//!
//! Recognizes simple foreground commands and `&&` chains whose exit status
//! proves which check kinds passed or failed, rejecting pipes, `||`, `&`,
//! grouping/substitutions, conditionals, heredocs, and unclosed quotes.

/// Command-line prefixes that verify: build, test, type check.
const QUEUED_CHECKS: &str = "
    cargo test, cargo check, cargo build, cargo clippy,
    pytest, python -m pytest, python3 -m pytest,
    npm test, npm run test, npm run build, npm run typecheck, npm run check,
    yarn test, yarn build, pnpm test, pnpm build, bun test,
    go test, go build, go vet";

const CHECKS: &str = "
    cargo nextest, tox,
    tsc, npx tsc, jest, npx jest, vitest, npx vitest,
    make test, make check,
    mvn test, mvn verify, gradle test, ./gradlew test, ./gradlew build,
    dotnet test, dotnet build, mypy, pyright, ctest";

const KEYWORDS: &[&str] = &[
    "!", "if", "then", "elif", "else", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "select", "function", "[[", "]]", "{", "}",
];

mod queue;
mod scope;
pub(super) use queue::{holds_itself, queued_command, with_words_replaced, without_run};
pub(super) use scope::{covers, is_local, is_public_check, local_scope};

/// Target scopes proved by a passing check. If the whole command failed,
/// require a successful recheck covering all possible failed targets only
/// when the failed check family is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CheckRun {
    pub scopes: Vec<String>,
    /// Independent successful blocks of a partially failed local run.
    pub passed_scopes: Vec<String>,
    pub failure_proven: bool,
}

/// Analyze a shell command line, evaluating extra prefixes lazily (M-21).
pub(super) fn analyze_lazy<'a>(
    command: &str,
    extra: impl FnOnce() -> &'a [String],
) -> Option<CheckRun> {
    let (last, earlier_errexit, mut context) = lex_last_statement(command)?;
    let segments = parse_and_segments(&last)?;
    let (mut extra_fn, mut extra_slice) = (Some(extra), None);
    let mut scopes = Vec::new();
    let mut single = None;
    let mut failure_proven = !earlier_errexit;
    for (idx, seg) in segments.iter().enumerate() {
        let words = unwrap_segment(seg, idx + 1 == segments.len())?;
        let wrappers = &seg[..seg.len() - words.len()];
        let (inner, dir) = scope::run_command(&words).unwrap_or((&words, None));
        if let Some(kind) = match_segment(inner, &mut extra_fn, &mut extra_slice) {
            let mut options = context.clone();
            options.extend(wrappers.iter().map(|w| w.text.clone()));
            if let Some(dir) = dir {
                options.extend(["-C".into(), dir.into()]);
            }
            scope::extend(&mut scopes, kind, inner, &options);
            failure_proven &= single.is_none_or(|prev| prev == kind);
            single.get_or_insert(kind);
        } else {
            failure_proven = false;
            scope::remember_context(&mut context, &words);
        }
    }
    (!scopes.is_empty()).then_some(CheckRun {
        scopes,
        passed_scopes: vec![],
        failure_proven,
    })
}

/// Literal arguments of one simple foreground command, for matching file
/// annotations only. An argument cannot prove that a file was read in full.
pub(super) fn simple_words(command: &str) -> Option<Vec<String>> {
    let mut scanner = Scanner {
        src: command,
        b: command.as_bytes(),
        i: 0,
    };
    let mut words = Vec::new();
    while scanner.skip_ws(true) {
        let Tok::Word(word) = scanner.next_token()? else {
            return None;
        };
        if !word.is_env_assign || !words.is_empty() {
            words.push(word.text);
        }
    }
    Some(words)
}

fn match_segment<'a>(
    words: &[&str],
    extra_fn: &mut Option<impl FnOnce() -> &'a [String]>,
    extra_slice: &mut Option<&'a [String]>,
) -> Option<&'a str> {
    if words.is_empty() || scope::public_check(words) {
        return None;
    }
    let builtins = QUEUED_CHECKS
        .split(',')
        .chain(CHECKS.split(','))
        .map(str::trim);
    if let Some(m) = match_prefix_list(words, builtins) {
        return Some(m);
    }
    let cfg = *extra_slice.get_or_insert_with(|| extra_fn.take().map_or(&[], |f| f()));
    (!cfg.is_empty())
        .then(|| match_prefix_list(words, cfg.iter().map(|s| s.trim())))
        .flatten()
}

fn match_prefix_list<'a>(
    words: &[&str],
    prefixes: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let mut best: Option<(&'a str, usize)> = None;
    for prefix in prefixes {
        let (mut wi, mut count) = (words.iter(), 0usize);
        let ok = prefix.split_whitespace().all(|p| {
            count += 1;
            wi.next() == Some(&p)
        });
        if ok && count > 0 && best.is_none_or(|(_, n)| count > n) {
            best = Some((prefix, count));
        }
    }
    best.map(|(p, _)| p)
}

struct Word {
    text: String,
    is_env_assign: bool,
    any_quoted: bool,
}

enum Tok {
    Word(Word),
    Redir,
    And,
    Semi,
    Newline,
    Complex,
}

/// Inspect an earlier statement for premature exit (`exit`/`return`/`exec`)
/// or `set -e` / `set -o errexit`.
fn inspect_earlier_stmt(tokens: &[Tok]) -> (bool, bool) {
    let (mut may_exit, mut errexit) = (false, false);
    let (mut at_cmd, mut in_set, mut expect_o) = (true, false, false);
    for tok in tokens {
        match tok {
            Tok::And | Tok::Complex | Tok::Semi | Tok::Newline => {
                (at_cmd, in_set, expect_o) = (true, false, false);
            }
            Tok::Word(w) if at_cmd && !w.is_env_assign => {
                at_cmd = false;
                if !w.any_quoted {
                    may_exit |= matches!(w.text.as_str(), "exit" | "return" | "exec");
                    in_set = w.text == "set";
                }
            }
            Tok::Word(w) if in_set => match w.text.as_str() {
                s if expect_o => (errexit, expect_o) = (errexit || s == "errexit", false),
                "--" => in_set = false,
                "-o" => expect_o = true,
                s => {
                    errexit |= s == "-oerrexit"
                        || s.strip_prefix('-')
                            .is_some_and(|f| !f.starts_with('-') && f.contains('e'));
                }
            },
            Tok::Redir | Tok::Word(_) => {}
        }
    }
    (may_exit, errexit)
}

fn parse_and_segments(tokens: &[Tok]) -> Option<Vec<Vec<&Word>>> {
    let (mut segs, mut cur, mut saw) = (Vec::new(), Vec::new(), false);
    for tok in tokens {
        match tok {
            Tok::Complex | Tok::Semi | Tok::Newline => return None,
            Tok::And if !saw => return None,
            Tok::And => {
                segs.push(std::mem::take(&mut cur));
                saw = false;
            }
            Tok::Redir => saw = true,
            Tok::Word(w) => {
                saw = true;
                cur.push(w);
            }
        }
    }
    saw.then(|| {
        segs.push(cur);
        segs
    })
}

enum Wrap {
    Reject,
    NonCheck,
    Next(usize),
    Done,
}

fn unwrap_segment<'a>(seg: &[&'a Word], is_last: bool) -> Option<Vec<&'a str>> {
    let mut idx = 0;
    while let Some(w) = seg.get(idx) {
        if w.is_env_assign {
            idx += 1;
            continue;
        }
        if w.any_quoted {
            break;
        }
        match strip_wrapper(&w.text, seg, idx + 1, is_last) {
            Wrap::Reject => return None,
            Wrap::NonCheck => return Some(Vec::new()),
            Wrap::Next(next) => idx = next,
            Wrap::Done => break,
        }
    }
    Some(seg[idx..].iter().map(|w| w.text.as_str()).collect())
}

fn strip_wrapper(name: &str, seg: &[&Word], i: usize, is_last: bool) -> Wrap {
    const ENV_F: &[&str] = &[
        "-",
        "-i",
        "-0",
        "-v",
        "--ignore-environment",
        "--null",
        "--debug",
    ];
    const TIME_F: &[&str] = &["-p", "--portability", "-v", "--verbose", "-q", "--quiet"];
    if KEYWORDS.contains(&name) {
        return Wrap::Reject;
    }
    match name {
        "exit" | "return" => Wrap::Reject,
        "exec" if !is_last => Wrap::Reject,
        "exec" => Wrap::Next(skip_flags(seg, i, &["-a"], &["-c", "-l"], |_| false)),
        "timeout" => {
            let n = skip_flags(
                seg,
                i,
                &["-s", "-k", "--signal", "--kill-after"],
                &[],
                |s| s.starts_with('-'),
            );
            Wrap::Next((n + 1).min(seg.len()))
        }
        "nice" => Wrap::Next(skip_flags(seg, i, &["-n", "--adjustment"], &[], |s| {
            s.starts_with("--adjustment=")
                || s.strip_prefix('-')
                    .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })),
        "time" => Wrap::Next(skip_flags(
            seg,
            i,
            &["-f", "--format", "-o", "--output"],
            TIME_F,
            |_| false,
        )),
        "env" => {
            let n = skip_flags(seg, i, &["-u", "--unset", "-C", "--chdir"], ENV_F, |s| {
                ["--unset=", "--chdir=", "-u", "-C"]
                    .iter()
                    .any(|p| s.starts_with(p))
            });
            let split = seg.get(n).is_some_and(|w| {
                matches!(w.text.as_str(), "-S" | "--split-string")
                    || w.text.starts_with("--split-string=")
            });
            if split { Wrap::NonCheck } else { Wrap::Next(n) }
        }
        "command" => {
            let n = skip_flags(seg, i, &[], &["-p"], |_| false);
            if seg.get(n).is_some_and(|w| w.text.starts_with('-')) {
                return Wrap::NonCheck;
            }
            Wrap::Next(n)
        }
        _ => Wrap::Done,
    }
}

fn skip_flags(
    seg: &[&Word],
    mut i: usize,
    takes_arg: &[&str],
    exact: &[&str],
    extra: impl Fn(&str) -> bool,
) -> usize {
    while let Some(s) = seg.get(i).map(|w| w.text.as_str()) {
        if s == "--" {
            return i + 1;
        }
        if takes_arg.contains(&s) {
            i = (i + 2).min(seg.len());
        } else if exact.contains(&s) || extra(s) {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn track_nesting(w: &Word, at_cmd: bool, brace: &mut usize, comp: &mut usize) -> Option<bool> {
    if w.any_quoted {
        return Some(false);
    }
    if at_cmd {
        match w.text.as_str() {
            "{" => *brace += 1,
            "}" => *brace = brace.checked_sub(1)?,
            "if" | "for" | "while" | "until" | "case" => *comp += 1,
            "fi" | "done" | "esac" => *comp = comp.checked_sub(1)?,
            "then" | "elif" | "else" | "do" => {}
            _ => return Some(false),
        }
        return Some(true);
    }
    if w.text == "}" && *brace > 0 {
        *brace -= 1;
        return Some(true);
    }
    Some(false)
}

/// Keep the final statement and context changes in preceding statements.
/// Rejects unquoted `&`, heredoc `<<`, unclosed quotes/escapes, unbalanced
/// blocks, leading `;`, or earlier statements with `exit`/`return`/`exec`.
fn lex_last_statement(command: &str) -> Option<(Vec<Tok>, bool, Vec<String>)> {
    let (mut last, mut earlier_errexit) = (None, false);
    let mut context = vec![];
    scan_statements(command, |stmt| {
        if let Some(prev) = last.replace(stmt) {
            let (may_exit, errexit) = inspect_earlier_stmt(&prev);
            (!may_exit).then_some(())?;
            earlier_errexit |= errexit;
            if let Some(segments) = parse_and_segments(&prev) {
                for seg in segments {
                    let words: Vec<_> = seg.iter().map(|w| w.text.as_str()).collect();
                    scope::remember_context(&mut context, &words);
                }
            }
        }
        Some(())
    })?;
    Some((last?, earlier_errexit, context))
}

fn scan_statements(command: &str, mut finish: impl FnMut(Vec<Tok>) -> Option<()>) -> Option<()> {
    let mut sc = Scanner {
        src: command,
        b: command.as_bytes(),
        i: 0,
    };
    let mut cur = Vec::new();
    let (mut brace, mut comp, mut at_cmd) = (0usize, 0usize, true);
    while sc.skip_ws(true) {
        let tok = sc.next_token()?;
        match tok {
            Tok::Semi | Tok::Newline if brace > 0 || comp > 0 => {
                cur.push(Tok::Complex);
                at_cmd = true;
            }
            Tok::Semi | Tok::Newline => {
                if !cur.is_empty() {
                    finish(std::mem::take(&mut cur))?;
                } else if matches!(tok, Tok::Semi) {
                    return None;
                }
                at_cmd = true;
            }
            Tok::And | Tok::Complex => {
                cur.push(tok);
                at_cmd = true;
            }
            Tok::Redir => cur.push(Tok::Redir),
            Tok::Word(w) if track_nesting(&w, at_cmd, &mut brace, &mut comp)? => {
                cur.push(Tok::Complex);
                at_cmd = true;
            }
            Tok::Word(w) => {
                at_cmd = at_cmd && w.is_env_assign;
                cur.push(Tok::Word(w));
            }
        }
    }
    (brace == 0 && comp == 0).then_some(())?;
    if !cur.is_empty() {
        finish(cur)?;
    }
    Some(())
}

struct Scanner<'a> {
    src: &'a str,
    b: &'a [u8],
    i: usize,
}

impl<'a> Scanner<'a> {
    fn skip_line_cont(&mut self) -> bool {
        for pat in ["\\\n", "\\\r\n"] {
            if self.src[self.i..].starts_with(pat) {
                self.i += pat.len();
                return true;
            }
        }
        false
    }

    fn skip_ws(&mut self, comments: bool) -> bool {
        while let Some(&c) = self.b.get(self.i) {
            if matches!(c, b' ' | b'\t' | b'\r') {
                self.i += 1;
            } else if self.skip_line_cont() {
                continue;
            } else if comments && c == b'#' {
                self.i += self.src[self.i..]
                    .find('\n')
                    .unwrap_or(self.b.len() - self.i);
            } else {
                return true;
            }
        }
        false
    }

    fn next_token(&mut self) -> Option<Tok> {
        let next = self.b.get(self.i + 1).copied();
        let (step, tok) = match self.b[self.i] {
            b'\n' => (1, Tok::Newline),
            b';' if next == Some(b';') => (2, Tok::Complex),
            b';' => (1, Tok::Semi),
            b'&' if next == Some(b'&') => (2, Tok::And),
            b'&' if next == Some(b'>') => return self.read_redir(),
            b'&' | b')' => return None,
            b'|' => (
                1 + usize::from(matches!(next, Some(b'|' | b'&'))),
                Tok::Complex,
            ),
            b'(' => return self.skip_after(1, b'(', b')'),
            b'`' => return self.skip_after(1, 0, b'`'),
            b'$' if next == Some(b'(') => return self.skip_after(2, b'(', b')'),
            b'<' | b'>' => return self.read_redir(),
            _ => {
                let mut j = self.i;
                while self.b.get(j).is_some_and(u8::is_ascii_digit) {
                    j += 1;
                }
                if j > self.i && matches!(self.b.get(j), Some(b'>' | b'<')) {
                    self.i = j;
                    return self.read_redir();
                }
                return self.read_word().map(Tok::Word);
            }
        };
        self.i += step;
        Some(tok)
    }

    fn skip_after(&mut self, step: usize, open: u8, close: u8) -> Option<Tok> {
        self.i += step;
        self.skip_balanced(open, close)?;
        Some(Tok::Complex)
    }

    fn read_redir(&mut self) -> Option<Tok> {
        let (c, next) = (self.b[self.i], self.b.get(self.i + 1).copied());
        if matches!((c, next), (b'<' | b'>', Some(b'('))) {
            return self.skip_after(2, b'(', b')');
        }
        if c == b'<' && next == Some(b'<') {
            return None; // Heredoc `<<` / `<<<`.
        }
        self.i += match (c, next) {
            (b'&', Some(b'>')) if self.b.get(self.i + 2) == Some(&b'>') => 3,
            (b'&', Some(b'>')) | (b'>', Some(b'>' | b'|' | b'&')) | (b'<', Some(b'&' | b'>')) => 2,
            _ => 1,
        };
        self.skip_ws(false);
        let ch = *self.b.get(self.i)?;
        if ch == b'$' && self.b.get(self.i + 1) == Some(&b'(') {
            return self.skip_after(2, b'(', b')');
        }
        (!is_delim(ch) && ch != b'#').then_some(())?;
        self.read_word()?;
        Some(Tok::Redir)
    }

    fn read_word(&mut self) -> Option<Word> {
        let mut text = String::new();
        let (mut any_quoted, mut is_env_assign, mut saw_eq) = (false, false, false);
        while let Some(&c) = self.b.get(self.i) {
            if is_delim(c) || (c == b'$' && self.b.get(self.i + 1) == Some(&b'(')) {
                break;
            }
            match c {
                b'\\' if self.skip_line_cont() => {}
                b'\\' => {
                    any_quoted = true;
                    text.push(self.take_char(1)?);
                }
                b'\'' => {
                    any_quoted = true;
                    self.skip_single_quoted(Some(&mut text))?;
                }
                b'"' => {
                    any_quoted = true;
                    self.skip_double_quoted(Some(&mut text))?;
                }
                b'$' if self.b.get(self.i + 1) == Some(&b'{') => {
                    let start = self.i;
                    self.skip_after(2, b'{', b'}')?;
                    text.push_str(&self.src[start..self.i]);
                }
                b'=' => {
                    is_env_assign |= !saw_eq && !any_quoted && is_valid_var_name(&text);
                    saw_eq = true;
                    text.push('=');
                    self.i += 1;
                }
                _ => text.push(self.take_char(0)?),
            }
        }
        Some(Word {
            text,
            is_env_assign,
            any_quoted,
        })
    }

    fn take_char(&mut self, skip: usize) -> Option<char> {
        let ch = self.src.get(self.i + skip..)?.chars().next()?;
        self.i += skip + ch.len_utf8();
        Some(ch)
    }

    fn skip_single_quoted(&mut self, out: Option<&mut String>) -> Option<()> {
        let start = self.i + 1;
        let rel = self.src[start..].find('\'')?;
        if let Some(buf) = out {
            buf.push_str(&self.src[start..start + rel]);
        }
        self.i = start + rel + 1;
        Some(())
    }

    fn skip_double_quoted(&mut self, mut out: Option<&mut String>) -> Option<()> {
        self.i += 1;
        let mut chunk = self.i;
        while let Some(&c) = self.b.get(self.i) {
            match c {
                b'"' => {
                    if let Some(b) = out {
                        b.push_str(&self.src[chunk..self.i]);
                    }
                    self.i += 1;
                    return Some(());
                }
                b'\\' => {
                    if let Some(b) = out.as_deref_mut() {
                        b.push_str(&self.src[chunk..self.i]);
                    }
                    if !self.skip_line_cont() {
                        let &next = self.b.get(self.i + 1)?;
                        let esc = matches!(next, b'"' | b'\\' | b'$' | b'`');
                        if let Some(b) = out.as_deref_mut() {
                            b.push(if esc { next as char } else { '\\' });
                        }
                        self.i += 1 + usize::from(esc);
                    }
                    chunk = self.i;
                }
                b'$' if self.b.get(self.i + 1) == Some(&b'(') => {
                    _ = self.skip_after(2, b'(', b')')?
                }
                b'`' => _ = self.skip_after(1, 0, b'`')?,
                _ => self.i += 1,
            }
        }
        None
    }

    /// Skip until matching `close`; `open == 0` scans backticks (only `\` and `` ` ``).
    fn skip_balanced(&mut self, open: u8, close: u8) -> Option<()> {
        let mut depth = 1usize;
        while let Some(&c) = self.b.get(self.i) {
            match c {
                b'\\' => _ = self.take_char(1)?,
                b'\'' if open != 0 => self.skip_single_quoted(None)?,
                b'"' if open != 0 => self.skip_double_quoted(None)?,
                b'`' if open != 0 => _ = self.skip_after(1, 0, b'`')?,
                c if open != 0 && c == open => (depth, self.i) = (depth + 1, self.i + 1),
                c if c == close => {
                    (depth, self.i) = (depth - 1, self.i + 1);
                    if depth == 0 {
                        return Some(());
                    }
                }
                _ => self.i += 1,
            }
        }
        None
    }
}

fn is_delim(c: u8) -> bool {
    b" \t\r\n;&|<>()`".contains(&c)
}

fn is_valid_var_name(s: &str) -> bool {
    let mut b = s.bytes();
    b.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && b.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

#[cfg(test)]
#[path = "check_cmd_tests.rs"]
mod tests;
