"""On-demand Claude Code subagent lineage resolution (`lookups: ["lineage"]`).

Reads `<transcript_dir>/<session_id>/subagents/agent-<agent_id>.meta.json` only
when queried by `aigit-agent host hook`. Bounded to 64 KiB, symlink/special-file
safe, never modifies user files, and never uploads raw metadata.
"""

import os
import stat

from .strict_json import is_strict_int, read_regular_bytes, strict_json_loads

LINEAGE_META_MAX_BYTES = 64 * 1024


def _is_safe_agent_id(agent_id: str) -> bool:
    return bool(agent_id) and all(
        ch.isascii() and (ch.isalnum() or ch in ("-", "_")) for ch in agent_id
    )


def _is_safe_session_id(session_id: str) -> bool:
    return (
        bool(session_id)
        and session_id == session_id.strip()
        and session_id not in (".", "..")
        and not any(ch in session_id for ch in ("\r", "\n", "\0", "/", "\\"))
    )


def _is_valid_parent_id(parent_id: str, agent_id: str) -> bool:
    return (
        bool(parent_id)
        and parent_id == parent_id.strip()
        and parent_id != agent_id
        and not any(ch in parent_id for ch in ("\r", "\n", "\0"))
    )


def _is_real_dir(path: str) -> bool:
    try:
        st = os.lstat(path)
    except OSError:
        return False
    return not stat.S_ISLNK(st.st_mode) and stat.S_ISDIR(st.st_mode)


def _resolve_meta_path(payload: dict) -> tuple[str | None, str | None]:
    raw_agent = payload.get("agent_id")
    if not isinstance(raw_agent, str):
        return None, None
    agent_id = raw_agent.strip()
    if not _is_safe_agent_id(agent_id):
        return None, None

    raw_session = payload.get("session_id")
    if not isinstance(raw_session, str) or not _is_safe_session_id(raw_session):
        return None, None

    raw_transcript = payload.get("transcript_path")
    if (
        not isinstance(raw_transcript, str)
        or not raw_transcript
        or "\0" in raw_transcript
        or not os.path.isabs(raw_transcript)
        or raw_transcript.endswith(("/", "\\"))
    ):
        return None, None

    base = os.path.basename(raw_transcript)
    stem, ext = os.path.splitext(base)
    if ext != ".jsonl" or stem != raw_session:
        return None, None

    session_dir = raw_transcript[: -len(".jsonl")]
    subagents_dir = os.path.join(session_dir, "subagents")
    if not _is_real_dir(session_dir) or not _is_real_dir(subagents_dir):
        return None, None
    return agent_id, os.path.join(subagents_dir, f"agent-{agent_id}.meta.json")


def _extract_lineage(meta: dict, agent_id: str) -> dict | None:
    raw_parent = meta.get("parentAgentId")
    if raw_parent is None or raw_parent == "":
        parent = None
    elif isinstance(raw_parent, str):
        if not _is_valid_parent_id(raw_parent, agent_id):
            return None
        parent = raw_parent
    else:
        return None

    raw_depth = meta.get("spawnDepth")
    if raw_depth is not None and not is_strict_int(raw_depth):
        return None

    if parent is not None:
        if raw_depth is not None and raw_depth <= 1:
            return None
        return {"parent": parent}
    if raw_depth == 1:
        return {"parent_is_root": True}
    return None


def resolve_claude_lineage(payload: dict) -> dict | None:
    """Resolve Claude subagent lineage on demand; return `None` unless clearly proven."""
    agent_id, meta_path = _resolve_meta_path(payload)
    if agent_id is None or meta_path is None:
        return None
    raw, err = read_regular_bytes(meta_path, LINEAGE_META_MAX_BYTES)
    if err is not None or raw is None:
        return None
    try:
        meta = strict_json_loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    if not isinstance(meta, dict):
        return None
    return _extract_lineage(meta, agent_id)
