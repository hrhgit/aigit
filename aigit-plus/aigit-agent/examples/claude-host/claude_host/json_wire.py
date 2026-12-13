"""Strict JSON framing, bounded pipe I/O, and process-group safe v1 wire exchange."""

import json
import math
import os
import queue
import signal
import stat
import subprocess
import sys
import threading

from . import DIAG_BYTES, HOST_ID, MAX_FRAME, PROTOCOL_VERSION

DEFAULT_TIMEOUT_SECS = 30.0
TURN_END_TIMEOUT_SECS = 630.0
ACK_TIMEOUT_SECS = 10.0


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


def _close_if_idle(stream, th: threading.Thread | None = None) -> None:
    if stream is None or getattr(stream, "closed", False):
        return
    if th is not None and th.is_alive():
        return
    try:
        stream.close()
    except OSError:
        pass


def kill_process_tree(proc: subprocess.Popen) -> None:
    if os.name == "posix":
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except OSError:
            pass
    elif proc.poll() is None:
        try:
            subprocess.run(
                ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=5,
            )
        except (OSError, subprocess.SubprocessError):
            pass
    if proc.poll() is None:
        try:
            proc.kill()
        except OSError:
            pass


class BoundedLineReader:
    """Reads `\n`-terminated v1 JSON frames from a binary pipe with timeout and size caps."""

    def __init__(self, stream, max_bytes: int = MAX_FRAME):
        self._stream = stream
        self._q: queue.Queue[tuple[bytes | None, str | None]] = queue.Queue(maxsize=4)
        self.thread = threading.Thread(target=self._run, args=(stream, max_bytes), daemon=True)
        self.thread.start()

    def _run(self, stream, max_bytes: int) -> None:
        try:
            while True:
                line = stream.readline(max_bytes + 1)
                self._q.put((line, None))
                if not line or len(line) > max_bytes:
                    return
        except OSError as err:
            self._q.put((None, str(err)))

    def read_v1_object(self, timeout_secs: float, label: str) -> tuple[dict | None, str | None, bool]:
        try:
            line, io_err = self._q.get(timeout=timeout_secs)
        except queue.Empty:
            return None, f"{label}超时（{timeout_secs:g} 秒）", True
        if io_err is not None:
            return None, f"{label}读取失败：{io_err}", False
        if not line:
            return None, f"{label}收到空响应（残缺帧/EOF）", False
        if len(line) > MAX_FRAME:
            return None, f"{label}超过 {MAX_FRAME} 字节上限", True
        if not line.endswith(b"\n"):
            return None, f"{label}缺少换行结束符（残缺帧）", False
        try:
            obj = strict_json_loads(line.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as err:
            return None, f"{label} JSON 无效：{err}", False
        if not isinstance(obj, dict) or not is_v1(obj.get("version")) or not isinstance(obj.get("ok"), bool):
            return None, f"{label}协议版本或顶层字段不匹配（期望 v{PROTOCOL_VERSION} 对象）", False
        return obj, None, False


def write_frame_bounded(stream, data: bytes, timeout_secs: float) -> tuple[str | None, bool, threading.Thread]:
    done: queue.Queue[str | None] = queue.Queue(maxsize=1)

    def _worker() -> None:
        try:
            write_all_bytes(stream, data)
            done.put(None)
        except OSError as err:
            done.put(str(err))

    th = threading.Thread(target=_worker, daemon=True)
    th.start()
    try:
        err = done.get(timeout=timeout_secs)
    except queue.Empty:
        return f"向底座管道写帧超时（{timeout_secs:g} 秒）", True, th
    return err, False, th


def drain_stderr_async(stream) -> tuple[list[bytes], threading.Thread]:
    box: list[bytes] = []

    def _worker() -> None:
        try:
            head = stream.read(DIAG_BYTES)
            if head:
                box.append(head)
            while stream.read(4096):
                pass
        except OSError:
            pass

    th = threading.Thread(target=_worker, daemon=True)
    th.start()
    return box, th


def finish_proc(
    proc: subprocess.Popen,
    reader: BoundedLineReader | None = None,
    stderr_th: threading.Thread | None = None,
    writer_th: threading.Thread | None = None,
    kill_tree: bool = False,
    wait_secs: float = 5.0,
) -> int:
    # Kill the whole process group BEFORE wait() so proc.pid/pgid cannot be recycled.
    if kill_tree:
        kill_process_tree(proc)
    _close_if_idle(proc.stdin, writer_th)
    try:
        code = proc.wait(timeout=wait_secs)
    except subprocess.TimeoutExpired:
        kill_process_tree(proc)
        try:
            proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            pass
        code = 1

    threads = [t for t in (writer_th, reader.thread if reader else None, stderr_th) if t is not None]
    for th in threads:
        th.join(timeout=0.2)
    if any(th.is_alive() for th in threads):
        # A descendant is still holding an inherited pipe open; kill the process group.
        kill_process_tree(proc)
        for th in threads:
            th.join(timeout=0.3)

    _close_if_idle(proc.stdin, writer_th)
    _close_if_idle(proc.stdout, reader.thread if reader else None)
    _close_if_idle(proc.stderr, stderr_th)
    return code


def resolve_timeouts(moment: str) -> tuple[float, float] | str:
    override = os.environ.get("AIGIT_CLAUDE_HOST_TIMEOUT", "").strip()
    if override:
        try:
            secs = float(override)
        except ValueError:
            return f"AIGIT_CLAUDE_HOST_TIMEOUT 不是有效数字：{override!r}"
        if not math.isfinite(secs) or secs <= 0:
            return f"AIGIT_CLAUDE_HOST_TIMEOUT 必须大于 0：{override!r}"
        return secs, secs
    return (TURN_END_TIMEOUT_SECS if moment == "turn_end" else DEFAULT_TIMEOUT_SECS), ACK_TIMEOUT_SECS


def _reject_ack(proc, reader, stderr_th, ack: bool, ack_timeout: float, msg: str) -> int:
    w_th = None
    kill = False
    if ack and proc.stdin and not proc.stdin.closed:
        t = min(ack_timeout, 2.0)
        w_err, w_to, w_th = write_frame_bounded(proc.stdin, encode_json_line({"version": PROTOCOL_VERSION, "written": False}), t)
        kill = w_to
        if not w_err and not w_to:
            _, _, r_to = reader.read_v1_object(t, "读取拒绝回执确认")
            kill = r_to
    finish_proc(proc, reader, stderr_th, w_th, kill_tree=kill, wait_secs=1.0)
    sys.stderr.write(f"{HOST_ID}: {msg}\n")
    return 1


def _confirm_receipt(proc, reader, stderr_th, ack_timeout: float) -> int:
    w_err, w_to, w_th = write_frame_bounded(proc.stdin, encode_json_line({"version": PROTOCOL_VERSION, "written": True}), ack_timeout)
    if w_err or w_to:
        finish_proc(proc, reader, stderr_th, w_th, kill_tree=True)
        sys.stderr.write(f"{HOST_ID}: 发送 written:true 回执失败：{w_err}\n")
        return 1
    resp2, err2, kill2 = reader.read_v1_object(ack_timeout, "读取底座回执确认")
    if err2 or resp2 is None:
        finish_proc(proc, reader, stderr_th, w_th, kill_tree=kill2, wait_secs=1.0)
        sys.stderr.write(f"{HOST_ID}: {err2}\n")
        return 1
    if resp2["ok"] is not True or not isinstance(resp2.get("confirmed"), bool):
        finish_proc(proc, reader, stderr_th, w_th, kill_tree=False, wait_secs=1.0)
        msg = resp2.get("message") if isinstance(resp2.get("message"), str) else str(resp2)
        sys.stderr.write(f"{HOST_ID}: 底座回执确认字段异常：{msg}\n")
        return 1
    code = finish_proc(proc, reader, stderr_th, w_th)
    if code != 0:
        sys.stderr.write(f"{HOST_ID}: 底座确认后退出非零（exit={code}）\n")
    return code


def _read_final_reply(
    proc,
    reader: BoundedLineReader,
    stderr_box: list[bytes],
    stderr_th: threading.Thread,
    w_th: threading.Thread | None,
    resp_timeout: float,
    ack_timeout: float,
    declared_lookups: set[str],
    lookup_handlers: dict,
) -> tuple[dict | None, threading.Thread | None, int]:
    seen_lookups: set[str] = set()
    while True:
        resp, err, kill_flag = reader.read_v1_object(resp_timeout, "读取底座回复")
        if err or resp is None:
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=kill_flag, wait_secs=1.0)
            sys.stderr.write(f"{HOST_ID}: {err}\n")
            return None, w_th, 1
        if resp["ok"] is not True:
            code = finish_proc(proc, reader, stderr_th, w_th, wait_secs=2.0)
            raw_msg = resp.get("message")
            detail = raw_msg.strip() if isinstance(raw_msg, str) and raw_msg.strip() else (b"".join(stderr_box).decode("utf-8", errors="replace").strip() or "底座返回失败")
            sys.stderr.write(f"{HOST_ID}: {detail}\n")
            return None, w_th, code if code != 0 else 1
        if "lookup" not in resp:
            return resp, w_th, 0
        kind = resp.get("lookup")
        if "reply" in resp or "ack" in resp or not isinstance(kind, str):
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=False, wait_secs=1.0)
            sys.stderr.write(f"{HOST_ID}: 底座查询帧格式异常：{resp}\n")
            return None, w_th, 1
        if kind not in declared_lookups or kind not in lookup_handlers:
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=False, wait_secs=1.0)
            sys.stderr.write(f"{HOST_ID}: 底座发起未声明或未知的查询：{kind!r}\n")
            return None, w_th, 1
        if kind in seen_lookups:
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=False, wait_secs=1.0)
            sys.stderr.write(f"{HOST_ID}: 底座重复发起查询：{kind!r}\n")
            return None, w_th, 1
        seen_lookups.add(kind)
        try:
            answer_bytes = encode_json_line({
                "version": PROTOCOL_VERSION,
                "lookup": kind,
                "result": lookup_handlers[kind](resp),
            })
        except OSError as enc_err:
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=False, wait_secs=1.0)
            sys.stderr.write(f"{HOST_ID}: 编码查询 {kind!r} 答复失败：{enc_err}\n")
            return None, w_th, 1
        w_err, w_to, w_th = write_frame_bounded(proc.stdin, answer_bytes, ack_timeout)
        if w_err or w_to:
            finish_proc(proc, reader, stderr_th, w_th, kill_tree=True)
            sys.stderr.write(f"{HOST_ID}: 发送查询 {kind!r} 答复失败：{w_err}\n")
            return None, w_th, 1


def exchange_with_base(
    agent_bin: str, self_program: str, workdir: str, hook_name: str, hook_input: dict,
    render_fn, out_stream=None, lookup_handlers=None,
) -> int:
    timeouts = resolve_timeouts(hook_input["event"]["moment"])
    if isinstance(timeouts, str):
        sys.stderr.write(f"{HOST_ID}: {timeouts}\n")
        return 1
    resp1_timeout, ack_timeout = timeouts
    raw_lookups = hook_input.get("lookups")
    declared_lookups = {x for x in raw_lookups if isinstance(x, str)} if isinstance(raw_lookups, list) else set()
    handlers = lookup_handlers or {}
    try:
        req_bytes = encode_json_line(hook_input)
        popen_kw = {"start_new_session": True} if os.name == "posix" else {"creationflags": getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)}
        proc = subprocess.Popen([agent_bin, "host", "hook", HOST_ID, self_program], cwd=workdir, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, **popen_kw)
    except OSError as err:
        sys.stderr.write(f"{HOST_ID}: 无法启动 {agent_bin}：{err}\n")
        return 1
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
    reader = BoundedLineReader(proc.stdout)
    stderr_box, stderr_th = drain_stderr_async(proc.stderr)

    w_err, w_to, w_th = write_frame_bounded(proc.stdin, req_bytes, resp1_timeout)
    if w_err or w_to:
        finish_proc(proc, reader, stderr_th, w_th, kill_tree=True)
        sys.stderr.write(f"{HOST_ID}: 向底座发送事件失败：{w_err}\n")
        return 1

    resp1, w_th, err_code = _read_final_reply(
        proc, reader, stderr_box, stderr_th, w_th,
        resp1_timeout, ack_timeout, declared_lookups, handlers,
    )
    if resp1 is None:
        return err_code

    native_bytes, ack, render_err = render_fn(hook_name, resp1, hook_input["replies"])
    if render_err is not None or native_bytes is None:
        return _reject_ack(proc, reader, stderr_th, ack, ack_timeout, render_err or "回复协议异常")
    if native_bytes:
        try:
            write_all_bytes(out_stream if out_stream is not None else sys.stdout.buffer, native_bytes)
        except OSError as err:
            return _reject_ack(proc, reader, stderr_th, ack, ack_timeout, f"写出原生 JSON 到 stdout 失败（未确认回执）：{err}")
    if not ack:
        code = finish_proc(proc, reader, stderr_th, w_th)
        if code != 0:
            sys.stderr.write(f"{HOST_ID}: 底座退出非零（exit={code}）{b''.join(stderr_box).decode('utf-8', errors='replace').strip()}\n")
        return code
    return _confirm_receipt(proc, reader, stderr_th, ack_timeout)
