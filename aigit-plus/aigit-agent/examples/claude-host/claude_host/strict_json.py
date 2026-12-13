"""Strict JSON framing and bounded byte I/O shared across claude_host modules."""

import json
import os
import stat
import sys

from . import MAX_FRAME, PROTOCOL_VERSION


def is_strict_int(val) -> bool:
    return isinstance(val, int) and not isinstance(val, bool)


def is_v1(val) -> bool:
    return is_strict_int(val) and val == PROTOCOL_VERSION


def _reject_constant(token: str):
    raise ValueError(f"JSON 不允许非标准常量：{token}")


def strict_json_loads(text: str):
    def no_dups(pairs: list[tuple[str, object]]) -> dict:
        out: dict = {}
        for k, v in pairs:
            if k in out:
                raise ValueError(f"JSON 存在重复键：{k}")
            out[k] = v
        return out

    return json.loads(text, object_pairs_hook=no_dups, parse_constant=_reject_constant)


def write_all_bytes(stream, data: bytes) -> None:
    view = memoryview(data)
    written = 0
    while written < len(data):
        n = stream.write(view[written:])
        if not is_strict_int(n) or n <= 0:
            raise OSError(f"输出未能写全（已写 {written}/{len(data)} 字节）")
        written += n
    stream.flush()


def encode_json_line(obj: dict) -> bytes:
    raw = (json.dumps(obj, ensure_ascii=False, separators=(",", ":"), allow_nan=False) + "\n").encode("utf-8")
    if len(raw) > MAX_FRAME:
        raise OSError(f"JSON 帧超过 {MAX_FRAME} 字节上限")
    return raw


def read_regular_bytes(path: str, max_bytes: int = 1024 * 1024) -> tuple[bytes | None, str | None]:
    if "\0" in path:
        return None, "路径含非法空字符"
    try:
        st = os.lstat(path)
    except OSError as err:
        return None, str(err)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        return None, "不是普通文件（符号链接或非普通文件）"
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_BINARY", 0) | getattr(os, "O_NONBLOCK", 0)
    try:
        fd = os.open(path, flags)
    except OSError as err:
        return None, str(err)
    try:
        fst = os.fstat(fd)
        if not stat.S_ISREG(fst.st_mode):
            return None, "不是普通文件"
        if fst.st_size > max_bytes:
            return None, f"超过只读核对上限（{max_bytes} 字节）"
        chunks, total = [], 0
        while chunk := os.read(fd, min(65536, max_bytes - total + 1)):
            total += len(chunk)
            if total > max_bytes:
                return None, f"超过只读核对上限（{max_bytes} 字节）"
            chunks.append(chunk)
        return b"".join(chunks), None
    except OSError as err:
        return None, str(err)
    finally:
        os.close(fd)


def read_stdin_json(stream=None) -> tuple[dict | None, str | None]:
    raw = (stream if stream is not None else sys.stdin.buffer).read(MAX_FRAME + 1)
    if isinstance(raw, str):
        raw = raw.encode("utf-8")
    if len(raw) > MAX_FRAME:
        return None, f"标准输入超过 {MAX_FRAME} 字节上限"
    try:
        data = strict_json_loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as err:
        return None, f"标准输入 JSON 无效：{err}"
    return (data, None) if isinstance(data, dict) else (None, "标准输入必须是 JSON 对象")
