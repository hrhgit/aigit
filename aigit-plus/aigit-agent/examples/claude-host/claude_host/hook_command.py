"""Recognize direct host hook invocations without executing shell text."""

import ntpath
import os
import posixpath

from . import PROGRAM_NAME

POSIX_OPERATORS = frozenset("\n\r;&|<>()")
WIN_OPERATORS = frozenset("\n\r&|<>()")


def _is_env_assignment(word: str) -> bool:
    name, sep, _ = word.partition("=")
    if not sep or not name:
        return False
    return name[0].isascii() and (name[0].isalpha() or name[0] == "_") and all(
        ch.isascii() and (ch.isalnum() or ch == "_") for ch in name[1:]
    )


def _strip_env_prefix(raw_tokens: list[tuple[str, bool]]) -> tuple[list[str], bool]:
    idx = 0
    while idx < len(raw_tokens) and raw_tokens[idx][1] and _is_env_assignment(raw_tokens[idx][0]):
        idx += 1
    return [tok for tok, _ in raw_tokens[idx:]], idx > 0


def _path_basename(path: str, posix: bool) -> str:
    return posixpath.basename(path) if posix else ntpath.basename(path)


def _starts_with_token_prefix(text: str, prefix: str, posix: bool) -> bool:
    if not text.startswith(prefix):
        return False
    if len(text) == len(prefix):
        return True
    nxt = text[len(prefix)]
    return nxt.isspace() or nxt in (POSIX_OPERATORS if posix else WIN_OPERATORS)


def _scan_posix_double_quote(cmd: str, i: int, buf: list[str]) -> tuple[int, bool, bool, bool]:
    """Scan inside POSIX double quotes starting after `"`; return (next_i, has_op, has_exp, unclosed)."""
    n = len(cmd)
    has_op = has_exp = False
    while i < n:
        ch = cmd[i]
        if ch == '"':
            return i + 1, has_op, has_exp, False
        if ch == "\\":
            if i + 1 >= n:
                return n, has_op, has_exp, True
            nxt = cmd[i + 1]
            if nxt == "\n":
                has_op = True
            elif nxt in ('"', "\\", "$", "`"):
                buf.append(nxt)
            else:
                buf.extend(("\\", nxt))
            i += 2
            continue
        if ch in ("$", "`"):
            has_exp = True
        buf.append(ch)
        i += 1
    return n, has_op, has_exp, True


def _parse_posix_command(cmd: str) -> tuple[list[tuple[list[str], bool]], bool, str | None]:
    segments: list[tuple[list[str], bool]] = []
    seg_tokens: list[tuple[str, bool]] = []
    buf: list[str] = []
    in_tok = tok_eq = has_op = has_comment = has_exp = unclosed = False
    unclosed_first: str | None = None

    def flush_seg() -> None:
        nonlocal in_tok, tok_eq
        if in_tok:
            seg_tokens.append(("".join(buf), tok_eq))
            buf.clear()
            in_tok = tok_eq = False
        if seg_tokens:
            words, has_env = _strip_env_prefix(seg_tokens)
            if words:
                segments.append((words, has_env))
            seg_tokens.clear()

    i, n = 0, len(cmd)
    while i < n:
        ch = cmd[i]
        if ch in (" ", "\t"):
            if in_tok:
                seg_tokens.append(("".join(buf), tok_eq))
                buf.clear()
                in_tok = tok_eq = False
            i += 1
        elif ch in POSIX_OPERATORS:
            has_op = True
            flush_seg()
            i += 1
        elif ch == "#" and not in_tok:
            has_comment = True
            nl = cmd.find("\n", i)
            if nl == -1:
                break
            has_op = True
            flush_seg()
            i = nl + 1
        elif ch == "'":
            in_tok = True
            end = cmd.find("'", i + 1)
            if end == -1:
                buf.append(cmd[i + 1:])
                unclosed = True
                break
            buf.append(cmd[i + 1:end])
            i = end + 1
        elif ch == '"':
            in_tok = True
            i, dq_op, dq_exp, unclosed = _scan_posix_double_quote(cmd, i + 1, buf)
            has_op, has_exp = has_op or dq_op, has_exp or dq_exp
            if unclosed:
                break
        elif ch == "\\":
            if i + 1 >= n:
                unclosed = True
                break
            if cmd[i + 1] == "\n":
                has_op = True
            else:
                in_tok = True
                buf.append(cmd[i + 1])
            i += 2
        else:
            in_tok = True
            has_exp = has_exp or ch in ("$", "`")
            tok_eq = tok_eq or ch == "="
            buf.append(ch)
            i += 1

    if unclosed:
        if not seg_tokens and in_tok:
            unclosed_first = "".join(buf)
        elif seg_tokens:
            words, has_env = _strip_env_prefix(seg_tokens)
            if words:
                segments.append((words, has_env))
    else:
        flush_seg()

    is_simple = len(segments) == 1 and not segments[0][1] and not (has_op or has_comment or has_exp or unclosed)
    return segments, is_simple, unclosed_first


def _parse_windows_command(cmd: str) -> tuple[list[tuple[list[str], bool]], bool, str | None]:
    segments: list[tuple[list[str], bool]] = []
    seg_tokens: list[str] = []
    buf: list[str] = []
    in_tok = in_quote = has_op = has_exp = False
    unclosed_first: str | None = None

    def flush_seg() -> None:
        nonlocal in_tok
        if in_tok:
            seg_tokens.append("".join(buf))
            buf.clear()
            in_tok = False
        if seg_tokens:
            segments.append((list(seg_tokens), False))
            seg_tokens.clear()

    for ch in cmd:
        has_exp = has_exp or ch == "%"
        if in_quote:
            if ch == '"':
                in_quote = False
            else:
                buf.append(ch)
        elif ch in (" ", "\t"):
            if in_tok:
                seg_tokens.append("".join(buf))
                buf.clear()
                in_tok = False
        elif ch in WIN_OPERATORS:
            has_op = True
            flush_seg()
        elif ch == '"':
            in_tok = in_quote = True
        else:
            in_tok = True
            buf.append(ch)

    if in_quote:
        if not seg_tokens and in_tok:
            unclosed_first = "".join(buf)
        elif seg_tokens:
            segments.append((list(seg_tokens), False))
    else:
        flush_seg()

    is_simple = len(segments) == 1 and not (has_op or has_exp or in_quote)
    return segments, is_simple, unclosed_first


def classify_command(cmd: str, program: str, ev_name: str, posix: bool | None = None) -> str:
    stripped = cmd.strip()
    if not stripped:
        return "other"
    use_posix = (os.name != "nt") if posix is None else posix
    segments, is_simple, unclosed_first = (
        _parse_posix_command(stripped) if use_posix else _parse_windows_command(stripped)
    )
    if is_simple and segments[0][0][0] == program:
        return "exact" if segments[0][0][1:] in (["hook", ev_name], ["hook"]) else "wrong_hook"

    if any(ch.isspace() for ch in program) and _starts_with_token_prefix(stripped, program, use_posix):
        return "unquoted_program"

    names = {PROGRAM_NAME, _path_basename(program, use_posix)}
    for words, _ in segments:
        if words[0] == program or _starts_with_token_prefix(words[0], program, use_posix):
            return "wrong_hook"
    if unclosed_first is not None:
        if unclosed_first == program or _starts_with_token_prefix(unclosed_first, program, use_posix):
            return "wrong_hook"
        if _path_basename(unclosed_first, use_posix) in names:
            return "stale_program"
    for words, _ in segments:
        if _path_basename(words[0], use_posix) in names:
            return "stale_program"
    return "other"
