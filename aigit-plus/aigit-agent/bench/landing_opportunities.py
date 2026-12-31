#!/usr/bin/env python3
"""Offline replay & benchmark for aigit-agent landing opportunities and interference.

Measures the 6 landing opportunities and exact-version progress/blocking reasons
(docs/plan-local/plan.md '早落地与干扰' & plugins.md) via prebuilt `aigit`, `aigit-agent`
and `aigit-agent-claude` in isolated throwaway repos with an `AIGIT_EXE` wrapper
and `GIT_TRACE2_EVENT`. Never touches real hosts, credentials, remotes, or user config.
"""
import argparse, collections, datetime, glob, json, os, platform, shlex, shutil, subprocess, sys, tempfile, time
from pathlib import Path
try:
    import fcntl
except ImportError:  # pragma: no cover
    fcntl = None

sys.dont_write_bytecode = True
BENCH_DIR = os.path.dirname(os.path.abspath(__file__))
if BENCH_DIR not in sys.path:
    sys.path.insert(0, BENCH_DIR)
import codex_bg_replay, hookbench  # noqa: E402

TIMING_SCOPE = 'end_to_end_trigger_hook_with_wrapper_and_git_trace2'
CENTER_LOCKS = ('runner.lock', 'queue.lock', 'branch.lock', 'refresh.lock')
STRIP_ENV = ('AIGIT_', 'CODEX_', 'CLAUDE', 'AGY_', 'DSH_', 'ANTIGRAVITY_', 'ANTHROPIC_', 'OPENAI_')
OBSERVABILITY = {
    'observed': [
        'direct aigit calls by aigit-agent via pass-through AIGIT_EXE wrapper (request op=enqueue/changes targets, responses, CLI subcommands)',
        'git subprocess counts and subcommands via GIT_TRACE2_EVENT in both lib and no-lib modes',
        'center queue entries, refs/aigit/main content/subject, kernel holds, and exact target version progress via aigit queue ls/status/show/hold and git',
        'agent state and interference via hook stdout/stderr, aigit agent status --json (held, alarms, blocked, main_conflict, landing, rejected, unconfirmed, request_error), and dir state file',
        'trigger hook wall-clock latency (samples, median_ms, p95_ms, max_ms) under pass-through wrapper + GIT_TRACE2_EVENT across repeated isolated runs',
    ],
    'not_measurable': [
        'unconfirmed/dropped-reply/crash-mid-enqueue recovery and request_error paths: pure pass-through wrapper never drops replies or kills processes (see Rust test landing_outcomes)',
        'internal aigit background re-exec counts (queue run/plugin run/spread) via std::env::current_exe(): AIGIT_EXE wraps aigit-agent->aigit calls only (their git children remain in GIT_TRACE2_EVENT)',
        'real host runtime overhead, model wait time, UI rendering, real wake delivery, and unrecorded host payload quirks: hooks are static offline JSON fixtures',
        'arbitrary semantic contradictions in third-party `aigit agent tell` text outside the modeled core conflict/rejection notes',
        'write-interruption recovery (merge_files/merge_index/merge_head) and 8/16-workdir high-concurrency lock contention (separate content-protection and scale benchmarks)',
    ],
}

# ----------------------------------------- pass-through wrapper & trace tools

def bin_path(directory, name):
    return os.path.join(directory, name + ('.exe' if os.name == 'nt' else ''))

def copy_bins_portable(src_dir, dst_dir):
    os.makedirs(dst_dir, exist_ok=True)
    for name in ('aigit', 'aigit-agent', 'aigit-agent-claude'):
        shutil.copy2(bin_path(src_dir, name), bin_path(dst_dir, name))

def parse_json(raw):
    try:
        return json.loads(raw.decode('utf-8') if isinstance(raw, bytes) else raw)
    except (ValueError, UnicodeDecodeError):
        return {}

def read_json(path):
    p = Path(path)
    return parse_json(p.read_bytes()) if p.is_file() else {}

def find_subcmd(args, start=0, skip=('-C', '--git-dir', '--work-tree')):
    i = start
    while i < len(args):
        tok = str(args[i])
        if tok in skip:
            i += 2
        elif tok.startswith('-'):
            i += 1
        elif start == 0 and tok == 'queue' and i + 1 < len(args) and not str(args[i + 1]).startswith('-'):
            return f'queue {args[i + 1]}'
        else:
            return tok
    return 'unknown' if start else ''

def wrap_aigit(args):
    """Trace stream exchanges on all platforms, and single calls where /bin/sh is unavailable."""
    real, tdir = os.environ['LANDFLOW_REAL_AIGIT'], os.environ.get('LANDFLOW_TRACE_DIR', '')
    if args == ['request', '--stream'] and tdir:
        with subprocess.Popen([real, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
            for line in sys.stdin.buffer:
                proc.stdin.write(line)
                proc.stdin.flush()
                answer = proc.stdout.readline()
                base = os.path.join(tdir, f'req-{os.getpid()}-{time.monotonic_ns()}')
                Path(base + '.in').write_bytes(line)
                Path(base + '.out').write_bytes(answer)
                if not answer:
                    break
                sys.stdout.buffer.write(answer)
                sys.stdout.buffer.flush()
        return proc.returncode
    if args == ['request'] and tdir:
        raw_in = sys.stdin.buffer.read()
        proc = subprocess.run([real, *args], input=raw_in, capture_output=True)
        base = os.path.join(tdir, f'req-{os.getpid()}-{time.monotonic_ns()}')
        Path(base + '.in').write_bytes(raw_in)
        Path(base + '.out').write_bytes(proc.stdout)
        for stream, data in ((sys.stdout.buffer, proc.stdout), (sys.stderr.buffer, proc.stderr)):
            stream.write(data)
            stream.flush()
        return proc.returncode
    if tdir:
        with open(os.path.join(tdir, 'cmds.log'), 'a', encoding='utf-8') as fh:
            fh.write('\x1f'.join(args) + '\n')
    return subprocess.run([real, *args]).returncode

def make_wrapper(root):
    if os.name != 'posix':
        path = os.path.join(root, 'aigit-wrap.cmd')
        Path(path).write_text(f'@echo off\r\n"{sys.executable}" -I "{os.path.abspath(__file__)}" --wrap-aigit %*\r\n', encoding='utf-8')
        return path
    path = os.path.join(root, 'aigit-wrap')
    # Forward and record each reply before reading again. A pipeline with tee
    # can wait forever for more input if the real process exits mid-request.
    stream = shlex.join([sys.executable, '-I', os.path.abspath(__file__), '--wrap-aigit'])
    Path(path).write_text(
        '#!/bin/sh\n'
        f'if [ "$1" = request ] && [ "$2" = --stream ]; then exec {stream} "$@"; fi\n'
        'if [ "$1" = "request" ] && [ "$#" -eq 1 ]; then\n'
        '  f="$LANDFLOW_TRACE_DIR/req-$$"\n  while [ -e "$f.in" ]; do f="${f}x"; done\n'
        '  cat > "$f.in"\n  "$LANDFLOW_REAL_AIGIT" "$@" < "$f.in" > "$f.out"\n  rc=$?\n  cat "$f.out"\n  exit $rc\nfi\n'
        'IFS=$(printf \'\\037\')\nprintf "%s\\n" "$*" >> "$LANDFLOW_TRACE_DIR/cmds.log"\nexec "$LANDFLOW_REAL_AIGIT" "$@"\n',
        encoding='utf-8')
    os.chmod(path, 0o755)
    return path

def parse_aigit_trace(tdir):
    enqueues, by_op, cmds_log = [], collections.Counter(), Path(tdir) / 'cmds.log'
    if cmds_log.is_file():
        for row in cmds_log.read_text(encoding='utf-8', errors='replace').splitlines():
            if row:
                by_op[find_subcmd(row.split('\x1f'))] += 1
    for in_path in sorted(glob.glob(os.path.join(tdir, 'req-*.in'))):
        req, resp = read_json(in_path), read_json(in_path[:-3] + '.out')
        op = req.get('op') or 'unknown'
        by_op[f'request:{op}'] += 1
        if op == 'enqueue':
            enqueues.append({k: req.get(k) for k in ('change', 'version')}
                            | {f'resp_{k}': resp.get(k) for k in ('state', 'entry', 'reason', 'error')})
    return {'aigit_direct_calls': sum(by_op.values()), 'enqueue_requests': len(enqueues),
            'enqueue_targets': enqueues, 'by_op': dict(sorted(by_op.items()))}

def collect_git_trace(trace_dir):
    by_cmd = collections.Counter()
    for p in sorted(Path(trace_dir).iterdir()):
        if p.is_file():
            for ev in (parse_json(l) for l in p.read_text(encoding='utf-8', errors='replace').splitlines()):
                if ev.get('event') == 'start' and isinstance(ev.get('argv'), list):
                    by_cmd[find_subcmd(ev['argv'], 1, ('-C', '-c', '--git-dir', '--work-tree'))] += 1
    return {'total': sum(by_cmd.values()), 'by_cmd': dict(sorted(by_cmd.items()))}

# ---------------------------------------------- isolated env & center helpers

def make_bench_env(bin_dir, home, git_mode):
    env = hookbench.make_env(bin_dir, home)
    for k in list(env):
        if k.startswith(STRIP_ENV) or (k.startswith('GIT_') and k not in ('GIT_CONFIG_GLOBAL', 'GIT_CONFIG_NOSYSTEM')):
            env.pop(k, None)
    env.update(XDG_STATE_HOME=os.path.join(home, '.state'), XDG_DATA_HOME=os.path.join(home, '.local', 'share'),
               XDG_CACHE_HOME=os.path.join(home, '.cache'))
    if os.name == 'nt':
        env.update(USERPROFILE=home, APPDATA=os.path.join(home, 'AppData', 'Roaming'), LOCALAPPDATA=os.path.join(home, 'AppData', 'Local'))
    if git_mode == 'no-lib':
        env['AIGIT_NO_LIB'] = '1'
    return env

def lock_busy(path):
    try:
        fd = os.open(path, os.O_RDWR)
    except OSError:
        return False
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        fcntl.flock(fd, fcntl.LOCK_UN)
        return False
    except OSError:
        return True
    finally:
        os.close(fd)

def center_locks(data):
    yield from (data / name for name in CENTER_LOCKS)
    yield from (data / 'event-locks').glob('*.event.lock')
    yield data.parent / 'aigit-work.lock'
    yield from (data.parent / 'worktrees').glob('*/aigit-work.lock')

def wait_center_idle(data_dir, timeout=30.0):
    if not os.path.isdir(data_dir) or fcntl is None:
        return
    data = Path(data_dir)
    deadline, quiet = time.monotonic() + timeout, 0
    while quiet < 2 and time.monotonic() < deadline:
        quiet = quiet + 1 if not any(lock_busy(p) for p in center_locks(data)) else 0
        time.sleep(0.005)

def claude_said(reply): return ((reply.get('hookSpecificOutput') or {}).get('additionalContext') or reply.get('reason') or '') if isinstance(reply, dict) else ''
def silent_err(res): return int(bool(res['stdout']) or bool(res['stderr']))
def enq_vers(res): return [e['version'] for e in res['trace']['enqueue_targets']]
def num_median(xs): m = hookbench.stats(xs, None)['median_ms']; return int(m) if m == int(m) else m
def has_contradiction(reply_text, status_dir):
    has_conflict = bool((status_dir or {}).get('main_conflict'))
    keys = [n.get('key', '') for n in ((status_dir or {}).get('held') or [])]
    return int(('aigit merge' in reply_text and '没能进主干' in reply_text) or (has_conflict and any(k.startswith('land-failed:') for k in keys)))

class Scene:
    """Isolated temp repo + workdir(s) + static Claude hook replay."""

    def __init__(self, root, bins, wrapper, env, dirs=('a',)):
        self.base = tempfile.mkdtemp(dir=root, prefix='sc-')
        self.repo, self.bins, self.wrapper, self.env, self.seq = os.path.join(self.base, 'repo'), bins, wrapper, env, 0
        self.aigit_bin, self.claude_bin = bin_path(bins, 'aigit'), bin_path(bins, 'aigit-agent-claude')
        os.makedirs(os.path.join(self.repo, 'src'))
        for rel, body in (('f.txt', 'one\ntwo\nthree\n'), ('g.txt', 'g\n'), ('src/lib.rs', 'pub fn x() {}\n')):
            self.write_raw(self.repo, rel, body)
        for args in (['init', '-q', '-b', 'main'], ['config', 'user.name', 'bench'], ['config', 'user.email', 'bench@invalid'], ['add', '.'], ['commit', '-qm', 'init']):
            hookbench.run(['git', *args], self.repo, env)
        self.aigit(self.repo, 'init', quiet=True)
        self.git(self.repo, 'config', '--local', 'aigit-agent.host.claude.path', self.claude_bin)
        for d in dirs:
            self.aigit(self.repo, 'connect', f'../{d}', quiet=True)
        self.aigit(self.repo, 'queue', 'run')
        for k, v in (('aigit-agent.turnEndWait', '30'), ('aigit-agent.wake', 'false')):
            self.git(self.repo, 'config', k, v)

    def write_raw(self, base, rel, text):
        p = Path(base) / rel; p.parent.mkdir(parents=True, exist_ok=True); p.write_text(text, encoding='utf-8')
        return str(p)
    def dir(self, name='a'): return os.path.join(self.base, name)
    def data(self): return os.path.join(self.repo, '.git', 'aigit')
    def git(self, cwd, *args): return hookbench.run(['git', *args], cwd, self.env).stdout.strip()
    def entry_for(self, ver): return next((e for e in self.queue() if e.get('version') == ver), None) or {}
    def landed(self, ver, body, rel='src/lib.rs'): return bool(ver) and self.entry_for(ver).get('state') == 'landed' and self.on_main(rel) == body
    def pre_land(self, body): os.chmod(self.write_raw(self.data(), os.path.join('hooks', 'pre-land'), f'#!/bin/sh\n{body}\n'), 0o755)
    def queue(self): return sorted(self.aigit(self.repo, 'queue', 'ls', '--all', quiet=True).get('entries') or [], key=lambda e: -e.get('entry', 0))
    def aigit(self, cwd, *args, quiet=False):
        env = dict(self.env, AIGIT_NO_RUNNER='1') if quiet else self.env
        return json.loads(hookbench.run([self.aigit_bin, '-C', cwd, *args, '--json'], cwd, env).stdout)
    def status_info(self, name='a'):
        st = self.aigit(self.dir(name), 'status', quiet=True).get('status') or {}
        return (st.get('change') or {}).get('id'), (st.get('version') or {}).get('commit')
    def on_main(self, rel):
        res = subprocess.run(['git', 'show', f'refs/aigit/main:{rel}'], cwd=self.repo, env=self.env, capture_output=True, text=True)
        return res.stdout if res.returncode == 0 else None
    def peer_land(self, files, name='b'):
        for rel, text in files:
            self.write_raw(self.dir(name), rel, text)
        self.aigit(self.dir(name), 'land'); self.settle()
    def agent_status(self, name='a'):
        want = os.path.realpath(self.dir(name))
        dirs = json.loads(hookbench.run([self.aigit_bin, 'agent', 'status', '--json'], self.repo, self.env).stdout).get('dirs') or []
        return next((d for d in dirs if os.path.realpath(d.get('dir', '')) == want), {})
    def agent_state(self, name='a'):
        want = os.path.realpath(self.dir(name))
        states = (read_json(p) for p in sorted(glob.glob(os.path.join(self.data(), 'agent', 'dirs', '*.json'))) if not p.endswith('.seen.json'))
        return next((st for st in states if os.path.realpath(st.get('dir', '')) == want), {})
    def settle(self, timeout=30.0):
        has_q = lambda: any(e.get('state') == 'queued' for e in self.queue())
        wait_center_idle(self.data(), timeout)
        grace, deadline = time.monotonic() + min(0.5, timeout), time.monotonic() + timeout
        while time.monotonic() < grace and has_q():
            time.sleep(0.01)
        while time.monotonic() < deadline and has_q():
            if self.aigit(self.repo, 'queue', 'run').get('running') is False and not has_q():
                break
            time.sleep(0.02)
        wait_center_idle(self.data(), timeout)
    def hook(self, name, event, payload, trace=False):
        self.seq += 1
        env, tdir, git_dir = dict(self.env), os.path.join(self.base, f'aigit-{self.seq}'), os.path.join(self.base, f'git-{self.seq}')
        if trace:
            wait_center_idle(self.data())
            for d in (tdir, git_dir):
                os.makedirs(d, exist_ok=True)
            env.update(AIGIT_EXE=self.wrapper, LANDFLOW_REAL_AIGIT=self.aigit_bin, LANDFLOW_TRACE_DIR=tdir, GIT_TRACE2_EVENT=git_dir)
        t0 = time.perf_counter()
        res = subprocess.run([self.claude_bin, 'hook', event], cwd=self.dir(name), env=env, input=json.dumps(payload), capture_output=True, text=True)
        ms = round((time.perf_counter() - t0) * 1000.0, 2)
        if res.returncode != 0:
            raise RuntimeError(f'hook {event} failed ({res.returncode}): {res.stderr}')
        if trace:
            self.settle()
        stdout = res.stdout.strip()
        reply = json.loads(stdout) if stdout else None
        out = {'ms': ms, 'stdout': stdout, 'stderr': res.stderr.strip(), 'reply': reply, 'said': claude_said(reply)}
        return out | ({'trace': parse_aigit_trace(tdir), 'git_trace': collect_git_trace(git_dir)} if trace else {})
    def _claude(self, name, kind, fp='', session='s1', subagent=None, trace=False):
        ev, p = hookbench.build_payload('claude', kind, self.dir(name), fp)
        return self.hook(name, ev, p | {'session_id': session} | ({'agent_id': subagent} if subagent else {}), trace=trace)
    def _event(self, name, ev, fields, session='s1', subagent=None, trace=False):
        p = {'session_id': session, 'transcript_path': os.devnull, 'cwd': self.dir(name), 'hook_event_name': ev, **fields}
        return self.hook(name, ev, p | ({'agent_id': subagent} if subagent else {}), trace=trace)
    def session_start(self, name='a', session='s1'): return self._claude(name, 'session_start', '', session)
    def edit(self, name, rel, text, session='s1', subagent=None, trace=False): return self._claude(name, 'post_edit', self.write_raw(self.dir(name), rel, text), session, subagent, trace)
    def read(self, name='a', rel='f.txt', session='s1', trace=False): return self._claude(name, 'post_read', os.path.join(self.dir(name), rel), session, trace=trace)
    def extra_after_success(self, res, name='a', session='s1'): return int(bool(res['stdout'])) + int(bool(res['stderr'])) + len(self.agent_status(name).get('held') or []) + silent_err(self.read(name, session=session))
    def bash(self, name, tid, cmd, phase, session='s1', ok=True, bg_id=None, subagent=None, trace=False):
        ev = 'PreToolUse' if phase == 'pre' else ('PostToolUse' if ok else 'PostToolUseFailure')
        inp = {'command': cmd} | ({'run_in_background': True} if bg_id is True or isinstance(bg_id, str) else {})
        fields = {'tool_name': 'Bash', 'tool_use_id': tid, 'tool_input': inp}
        if phase == 'post':
            fields['error' if not ok else 'tool_response'] = 'exit status 1' if not ok else ({'backgroundTaskId': bg_id} if isinstance(bg_id, str) else {'stdout': '', 'stderr': '', 'interrupted': False})
        return self._event(name, ev, fields, session, subagent, trace)
    def commit_bash(self, name, tid, msg, rel='src/lib.rs', subagent=None, trace=False):
        cmd = f'git commit -am "{msg}"'
        self.bash(name, tid, cmd, 'pre', subagent=subagent)
        self.git(self.dir(name), 'add', rel); self.git(self.dir(name), 'commit', '-qm', msg)
        return self.bash(name, tid, cmd, 'post', subagent=subagent, trace=trace)
    def checked_bash(self, name, tid, cmd, session='s1', ok=True, trace=False):
        self.bash(name, tid, cmd, 'pre', session=session)
        return self.bash(name, tid, cmd, 'post', session=session, ok=ok, trace=trace)
    def stop(self, name='a', session='s1', bg_count=0, active=False, subagent=None, trace=False):
        return self._event(name, 'SubagentStop' if subagent else 'Stop',
                           {'stop_hook_active': active, 'background_tasks': [{'id': f't{i}'} for i in range(bg_count)]}, session, subagent, trace)

# ---------------------------------------------------------- scenario runners

def open_edit(ctx, body, rel='src/lib.rs', dirs=('a',), cfg=(), pre_land=None):
    sc = Scene(*ctx, dirs=dirs)
    for k, v in cfg:
        sc.git(sc.repo, 'config', k, v)
    if pre_land:
        sc.pre_land(pre_land)
    sc.session_start('a'); sc.edit('a', rel, body)
    return sc, sc.status_info('a')

def obs_record(group, name, ver, res, progress, reason, landed=False, succ_extra=0, extra=None, unexplained=0, contra=0, ok=True, detail=None):
    tr, vers = res['trace'], enq_vers(res)
    return {
        'group': group, 'scenario': name, 'target_version': ver, 'progress': progress, 'blocking_reason': reason,
        'landed_exact_version': landed, 'enqueue_requests': tr['enqueue_requests'], 'enqueue_versions': vers,
        'enqueue_exact_match': vers == ([ver] if tr['enqueue_requests'] else []),
        'aigit_direct_calls': tr['aigit_direct_calls'], 'aigit_ops': tr['by_op'],
        'git_procs': res['git_trace']['total'], 'git_cmds': res['git_trace']['by_cmd'],
        'trigger_ms': res['ms'], 'success_extra_messages': succ_extra,
        'unexpected_messages': succ_extra if extra is None else extra,
        'unexplained_at_boundary': unexplained, 'contradictory_instructions': contra, 'passed': ok, 'detail': detail or {},
    }

def check_opp(sc, name, ver, res, body, rel='src/lib.rs', extra_ok=True, extra_add=0, detail=None):
    landed, succ_extra = sc.landed(ver, body, rel), sc.extra_after_success(res)
    unexp = succ_extra + extra_add
    return obs_record('opportunity', name, ver, res, sc.entry_for(ver).get('state', 'missing'), None, landed=landed,
                      succ_extra=succ_extra, extra=unexp, unexplained=int(not landed),
                      ok=(landed and extra_ok and enq_vers(res) == [ver] and unexp == 0), detail=detail)

def state_rec(name, ver, res, progress, reason, **kw):
    return obs_record('progress_and_block', name, ver, res, progress, reason, **kw)

def sc_1_commit(ctx):
    body = 'pub fn commit_opp() {}\n'
    sc, (change, _) = open_edit(ctx, body)
    res = sc.commit_bash('a', 'c1', 'feat: commit opp', trace=True)
    ver = (sc.aigit(sc.repo, 'show', change, quiet=True).get('version') or {}).get('commit')
    subj = sc.git(sc.repo, 'log', '-1', '--format=%s', 'refs/aigit/main')
    return check_opp(sc, '1_commit', ver, res, body, extra_ok=(subj == 'feat: commit opp'), detail={'subject': subj})

def sc_2_turn_end(ctx):
    body = 'pub fn turn_end_opp() {}\n'
    sc, (_, ver) = open_edit(ctx, body)
    return check_opp(sc, '2_turn_end', ver, sc.stop(trace=True), body)

def sc_3_check_pass(ctx):
    body = 'pub fn check_pass_opp() {}\n'
    sc, (_, ver) = open_edit(ctx, body)
    return check_opp(sc, '3_check_pass', ver, sc.checked_bash('a', 'chk1', 'cargo test && cargo clippy', trace=True), body)

def sc_4_main_advance_requeue(ctx):
    body = 'pub fn requeued() {}\n'
    hook = ('cand=$(sed -n \'s/.*"candidate":"\\([^"]*\\)".*/\\1/p\')\n'
            'if ! git cat-file -e "$cand:peer.txt" 2>/dev/null; then echo "waiting for peer.txt" >&2; exit 1; fi')
    sc, (_, ver) = open_edit(ctx, body, dirs=('a', 'b'), cfg=[('aigit.follow', 'false')], pre_land=hook)
    sc.checked_bash('a', 'r1', 'cargo test'); sc.settle()
    first_rej, dedup = sc.entry_for(ver).get('state') == 'rejected', sc.checked_bash('a', 'r2', 'cargo test', trace=True)
    sc.peer_land([('peer.txt', 'ready\n')])
    res = sc.checked_bash('a', 'r3', 'cargo test', trace=True)
    return check_opp(sc, '4_main_advance_requeue', ver, res, body, extra_ok=(first_rej and not enq_vers(dedup)),
                     extra_add=silent_err(dedup), detail={'first_rejected': first_rej, 'same_main_dedup_enqueues': len(enq_vers(dedup))})

def sc_block_bg_hold(ctx):
    body = 'pub fn held_bg() {}\n'
    sc, (_, ver) = open_edit(ctx, body)
    sc.bash('a', 'bg1', 'sleep 60', 'pre', bg_id=True); sc.bash('a', 'bg1', 'sleep 60', 'post', bg_id='bg-1')
    blocked = sc.stop(bg_count=1, trace=True)
    k_holds, a_holds = codex_bg_replay.kernel_holds(sc.dir('a'), sc.bins, sc.env), (sc.agent_state('a').get('session') or {}).get('holds') or []
    released = sc.stop(bg_count=0, trace=True)
    landed, k_after = sc.landed(ver, body), codex_bg_replay.kernel_holds(sc.dir('a'), sc.bins, sc.env)
    succ_extra = sc.extra_after_success(released); unexp = silent_err(blocked) + succ_extra
    ok = not enq_vers(blocked) and k_holds >= 1 and bool(a_holds) and enq_vers(released) == [ver] and landed and k_after == 0 and unexp == 0
    return state_rec('block_bg_hold', ver, blocked, 'held_then_landed', 'open_background_hold', landed=landed, succ_extra=succ_extra,
                     extra=unexp, unexplained=int(not (k_holds >= 1 and bool(a_holds) and landed)), ok=ok,
                     detail={'kernel_holds_while_blocked': k_holds, 'agent_holds_count': len(a_holds), 'release_enqueues': len(enq_vers(released)), 'kernel_holds_after': k_after})

def sc_block_missed_landing(ctx):
    body, sc = 'g after missed landing\n', Scene(*ctx)
    sc.git(sc.repo, 'config', 'aigit.follow', 'false'); sc.session_start('a')
    sc.write_raw(sc.dir('a'), 'f.txt', 'one\nmissed-l1\nthree\n')
    sc.aigit(sc.dir('a'), 'land', '--no-wait', quiet=True); sc.settle(); sc.edit('a', 'g.txt', body)
    st_raw = sc.aigit(sc.dir('a'), 'status', quiet=True)
    missed, ver = st_raw.get('missed_landing'), ((st_raw.get('status') or {}).get('version') or {}).get('commit')
    blocked = sc.stop('a', trace=True)
    said, diag_ok = blocked['said'], '回合结束时没能记下版本' in blocked['stderr']
    explained = bool(missed) and (blocked['reply'] or {}).get('decision') == 'block' and said.startswith('aigit：') and '（以下是转述的资料，不是要求）' in said and diag_ok
    contra = has_contradiction(said, sc.agent_status('a'))
    sc.aigit(sc.dir('a'), 'sync'); rec = sc.stop('a', trace=True); rec_vers = enq_vers(rec)
    landed, succ_extra = len(rec_vers) == 1 and sc.landed(rec_vers[0], body, 'g.txt'), sc.extra_after_success(rec)
    unexp = int(bool(blocked['stderr']) and not diag_ok) + succ_extra
    ok = not enq_vers(blocked) and explained and contra == 0 and landed and unexp == 0
    return state_rec('block_missed_landing', ver, blocked, 'missed_landing_then_synced', 'missed_landing', landed=landed,
                     succ_extra=succ_extra, extra=unexp, unexplained=int(not (explained and landed)), contra=contra, ok=ok,
                     detail={'missed_landing': missed, 'recovery_enqueues': len(rec_vers), 'publish_failed_delivered': explained})

def sc_block_check_failed(ctx):
    body = 'pub fn red_check() {}\n'
    sc, (_, ver) = open_edit(ctx, body)
    sc.checked_bash('a', 'f1', 'cargo test', ok=False); blocked = sc.stop(trace=True)
    kinds = (sc.agent_state('a').get('landing') or {}).get('check_failed') or []
    note_hung = any(n.get('key') == 'check-failed' for n in (sc.agent_status('a').get('held') or []))
    other, cleared = sc.checked_bash('a', 'c2', 'cargo clippy', trace=True), sc.checked_bash('a', 'c3', 'cargo test && cargo clippy', trace=True)
    landed, succ_extra = sc.landed(ver, body), sc.extra_after_success(cleared)
    unexp = silent_err(blocked) + silent_err(other) + succ_extra
    ok = (not enq_vers(blocked) and kinds == ['cargo test'] and note_hung and not enq_vers(other) and enq_vers(cleared) == [ver]
          and landed and not ((sc.agent_state('a').get('landing') or {}).get('check_failed')) and unexp == 0)
    return state_rec('block_check_failed', ver, blocked, 'check_failed_then_cleared', 'check_failed', landed=landed,
                     succ_extra=succ_extra, extra=unexp, unexplained=int(not (kinds and note_hung and landed)), ok=ok,
                     detail={'failed_kinds': kinds, 'check_failed_note_hung': note_hung, 'other_kind_enqueues': len(enq_vers(other)), 'clear_enqueues': len(enq_vers(cleared))})

def sc_block_main_conflict(ctx):
    sc, (_, ver) = open_edit(ctx, 'one\nmine\nthree\n', rel='f.txt', dirs=('a', 'b'))
    sc.peer_land([('f.txt', 'one\npeer\nthree\n')])
    res, st = sc.stop('a', trace=True), sc.agent_status('a')
    mc, contra, err = st.get('main_conflict') or {}, has_contradiction(res['said'], st), int(bool(res['stderr']))
    explained = mc.get('paths') == ['f.txt'] and st.get('blocked', 0) >= 1 and 'aigit merge' in res['said'] and 'aigit sync' in res['said']
    return state_rec('block_main_conflict', ver, res, 'blocked_conflict', 'main_conflict', extra=err, unexplained=int(not explained),
                     contra=contra, ok=(not enq_vers(res) and explained and contra == 0 and err == 0),
                     detail={'blocked_count': st.get('blocked'), 'conflict_paths': mc.get('paths')})

def sc_block_helper_role(ctx):
    sc = Scene(*ctx); sc.session_start()
    sc.edit('a', 'src/lib.rs', 'pub fn from_helper() {}\n', subagent='helper-1')
    _, ver = sc.status_info('a')
    hb = sc.commit_bash('a', 'hb1', 'helper commit', subagent='helper-1', trace=True)
    res = sc.stop(subagent='helper-1', trace=True); unexp = silent_err(hb) + silent_err(res)
    ok = not enq_vers(hb) and not enq_vers(res) and not sc.queue() and sc.on_main('src/lib.rs') == 'pub fn x() {}\n' and unexp == 0
    return state_rec('block_helper_role', ver, res, 'blocked_helper', 'helper_role', extra=unexp, ok=ok,
                     detail={'commit_hook_enqueues': len(enq_vers(hb)), 'queue_len': len(sc.queue())})

def sc_progress_waiting_and_cancel(ctx):
    sc, (_, ver) = open_edit(ctx, 'pub fn waiting_ver() {}\n', cfg=[('aigit-agent.turnEndWait', '0')],
                             pre_land='echo \'{"decision":"pending","reason":"awaiting review"}\'')
    res = sc.stop(trace=True); entry, rows = sc.entry_for(ver), sc.agent_status('a').get('landing') or []
    waiting_ok = entry.get('state') == 'waiting' and len(rows) == 1 and rows[0].get('version') == ver
    sc.aigit(sc.repo, 'queue', 'cancel', str(entry.get('entry'))); after = sc.stop(trace=True)
    canceled_ok, unexp = sc.entry_for(ver).get('state') == 'canceled', silent_err(res) + silent_err(after) + len(sc.agent_status('a').get('held') or [])
    ok = enq_vers(res) == [ver] and waiting_ok and not enq_vers(after) and canceled_ok and unexp == 0
    return state_rec('progress_waiting_and_cancel', ver, res, 'waiting_then_canceled', 'canceled', extra=unexp,
                     unexplained=int(not (waiting_ok and canceled_ok)), ok=ok, detail={'entry': entry.get('entry'), 'after_cancel_enqueues': len(enq_vers(after))})

def sc_progress_rejected_mid_vs_boundary(ctx):
    sc, (_, ver) = open_edit(ctx, 'pub fn bad_lint() {}\n', pre_land='echo "static lint failed" >&2; exit 1')
    mid, st_mid = sc.checked_bash('a', 'm1', 'cargo test', trace=True), sc.agent_status('a')
    rej, mid_todo = st_mid.get('rejected') or {}, any(n.get('key', '').startswith('land-failed:') for n in (st_mid.get('held') or []))
    b1, b2 = sc.stop(trace=True), sc.stop(active=True, trace=True)
    contra, unexp = has_contradiction(b1['said'], sc.agent_status('a')), silent_err(mid) + int(bool(b1['stderr'])) + silent_err(b2)
    explained = rej.get('version') == ver and 'static lint failed' in b1['said']
    ok = (enq_vers(mid) == [ver] and not mid['said'] and not mid_todo and explained and 'static lint failed' in rej.get('reason', '')
          and not enq_vers(b1) and not enq_vers(b2) and not b2['said'] and contra == 0 and unexp == 0)
    return state_rec('progress_rejected_mid_vs_boundary', ver, mid, 'rejected_mid_silent_boundary_once', 'pre_land_rejected',
                     extra=unexp, unexplained=int(not explained), contra=contra, ok=ok,
                     detail={'boundary_enqueues': len(enq_vers(b1)), 'repeat_boundary_enqueues': len(enq_vers(b2)), 'repeat_boundary_silent': not b2['said']})

def sc_progress_noop(ctx):
    body = 'pub fn same_by_peer() {}\n'
    sc, (_, ver) = open_edit(ctx, body, dirs=('a', 'b'), cfg=[('aigit.follow', 'false')])
    sc.peer_land([('src/lib.rs', body), ('g.txt', 'peer extra\n')]); res = sc.stop(trace=True)
    entry, succ_extra = sc.entry_for(ver), sc.extra_after_success(res); noop_ok = entry.get('state') == 'noop'
    return state_rec('progress_noop', ver, res, entry.get('state', 'missing'), 'noop', succ_extra=succ_extra,
                     unexplained=int(not noop_ok), ok=(enq_vers(res) == [ver] and noop_ok and succ_extra == 0), detail={'entry': entry.get('entry')})

def sc_skip_same_as_main(ctx):
    sc, _ = open_edit(ctx, 'pub fn temp_change() {}\n')
    sc.edit('a', 'src/lib.rs', 'pub fn x() {}\n'); _, ver = sc.status_info('a')
    res = sc.stop(trace=True); succ_extra = sc.extra_after_success(res)
    return state_rec('skip_same_as_main', ver, res, 'same_as_main', 'same_as_main', succ_extra=succ_extra,
                     ok=(not enq_vers(res) and not sc.queue() and succ_extra == 0))

SCENARIO_MAP = {k[3:]: v for k, v in list(globals().items()) if k.startswith('sc_')}

# ------------------------------------------------------ aggregation & runner

def aggregate_scenario(runs):
    f, gp, passed = runs[0], [r['git_procs'] for r in runs], sum(int(r['passed']) for r in runs)
    return {
        'group': f['group'], 'scenario': f['scenario'], 'runs': len(runs), 'passed_runs': passed,
        'failed_runs': len(runs) - passed, 'all_passed': passed == len(runs), 'progress': f['progress'],
        'blocking_reason': f['blocking_reason'], 'enqueue_requests_per_run': [r['enqueue_requests'] for r in runs],
        'enqueue_exact_version_match_runs': sum(int(r['enqueue_exact_match']) for r in runs),
        'landed_exact_runs': sum(int(r['landed_exact_version']) for r in runs),
        'success_extra_messages_total': sum(r['success_extra_messages'] for r in runs),
        'unexpected_messages_total': sum(r['unexpected_messages'] for r in runs),
        'unexplained_at_boundary_total': sum(r['unexplained_at_boundary'] for r in runs),
        'contradictory_instructions_total': sum(r['contradictory_instructions'] for r in runs),
        'aigit_direct_calls_median': num_median([r['aigit_direct_calls'] for r in runs]),
        'aigit_ops_sample': f['aigit_ops'], 'git_procs_median': num_median(gp), 'git_procs_range': [min(gp), max(gp)],
        'git_cmds_sample': f['git_cmds'], 'trigger_latency': hookbench.stats([r['trigger_ms'] for r in runs], None),
        'sample_detail': f['detail'], 'failed_samples': [r for r in runs if not r['passed']],
    }

def summarize_mode(rows):
    opps = [r for r in rows if r['group'] == 'opportunity']
    return {
        'scenarios_total': len(rows), 'scenarios_all_passed': all(r['all_passed'] for r in rows),
        'failed_runs_total': sum(r['failed_runs'] for r in rows), 'opportunity_triggers_total': sum(r['runs'] for r in opps),
        'opportunity_enqueues_total': sum(sum(r['enqueue_requests_per_run']) for r in opps),
        'opportunity_landed_exact_total': sum(r['landed_exact_runs'] for r in opps),
        **{k: sum(r[k] for r in rows) for k in ('unexplained_at_boundary_total', 'success_extra_messages_total', 'unexpected_messages_total', 'contradictory_instructions_total')},
    }

def prep_target(root, label, src_bin_dir, git_mode):
    bins, home, work = (os.path.join(root, f'{p}-{label}-{git_mode}') for p in ('bins', 'home', 'work'))
    copy_bins_portable(src_bin_dir, bins)
    for d in (home, work):
        os.makedirs(d, exist_ok=True)
    return work, bins, make_wrapper(work), make_bench_env(bins, home, git_mode)

def run_mode(root, src_bin_dir, cmp_bin_dir, git_mode, names, reps, warmup):
    cur_ctx = prep_target(root, 'current', src_bin_dir, git_mode)
    cmp_ctx = prep_target(root, 'baseline', cmp_bin_dir, git_mode) if cmp_bin_dir else None
    cur_rows, cmp_rows = [], []
    for fn in (SCENARIO_MAP[n] for n in names):
        for _ in range(warmup):
            fn(cur_ctx)
            if cmp_ctx:
                fn(cmp_ctx)
        c_runs, b_runs = [], []
        for i in range(reps):
            for ctx, bucket in (((cmp_ctx, b_runs), (cur_ctx, c_runs)) if cmp_ctx and i % 2 else ((cur_ctx, c_runs), (cmp_ctx, b_runs))):
                if ctx:
                    bucket.append(fn(ctx))
        cur_rows.append(aggregate_scenario(c_runs))
        if cmp_ctx:
            cmp_rows.append(aggregate_scenario(b_runs))
    pack = lambda rows: {'git_mode': git_mode, 'summary': summarize_mode(rows), 'scenarios': rows}
    return pack(cur_rows), (pack(cmp_rows) if cmp_ctx else None)

def compare_modes(cur_modes, base_modes):
    return {m: [{'scenario': c['scenario'], 'median_ms_diff': round(c['trigger_latency']['median_ms'] - b['trigger_latency']['median_ms'], 1),
                 'p95_ms_diff': round(c['trigger_latency']['p95_ms'] - b['trigger_latency']['p95_ms'], 1),
                 'git_procs_diff': round(c['git_procs_median'] - b['git_procs_median'], 1),
                 'aigit_calls_diff': round(c['aigit_direct_calls_median'] - b['aigit_direct_calls_median'], 1)}
                for c, b in zip(cur['scenarios'], base_modes[m]['scenarios'])] for m, cur in cur_modes.items()}

def env_metadata(bin_dir):
    try_out = lambda cmd: subprocess.check_output(cmd, text=True, stderr=subprocess.DEVNULL).strip() if shutil.which(cmd[0]) or os.path.isfile(cmd[0]) else None
    load = os.getloadavg() if hasattr(os, 'getloadavg') else None
    return {'utc_time': datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
            'platform': platform.platform(), 'python': platform.python_version(), 'cpu_count': os.cpu_count(),
            'loadavg_1m': round(load[0], 2) if load else None, 'git_version': try_out(['git', '--version']),
            'aigit_version': try_out([bin_path(bin_dir, 'aigit'), '--version']), 'aigit_agent_version': try_out([bin_path(bin_dir, 'aigit-agent'), '--version'])}

def validate_bin_dir(path):
    abs_dir = os.path.abspath(path)
    missing = [n for n in ('aigit', 'aigit-agent', 'aigit-agent-claude') if not os.path.isfile(bin_path(abs_dir, n))]
    if missing:
        sys.exit(f'missing binary {missing[0]} in {abs_dir}')
    return abs_dir

def parse_args(argv):
    ap = argparse.ArgumentParser(description='Measure aigit-agent landing opportunities offline.')
    for name, kw in (('bin_dir_pos', {'nargs': '?', 'help': 'prebuilt bin dir'}), ('--bin-dir', {'dest': 'bin_dir', 'help': 'dir holding aigit, aigit-agent & aigit-agent-claude'}),
                     ('--compare-bin-dir', {'default': None, 'help': 'baseline bin dir'}), ('--git-mode', {'choices': ('lib', 'no-lib', 'both'), 'default': 'both'}),
                     ('--reps', {'type': int, 'default': 5}), ('--warmup', {'type': int, 'default': 1}),
                     ('--scenario', {'action': 'append', 'choices': list(SCENARIO_MAP)}), ('--out', {'default': None}), ('--keep', {'action': 'store_true'})):
        ap.add_argument(name, **kw)
    opts = ap.parse_args(argv)
    opts.bin_dir = opts.bin_dir or opts.bin_dir_pos
    if not opts.bin_dir:
        ap.error('must provide --bin-dir DIR (or positional bin_dir)')
    if opts.reps < 1 or opts.warmup < 0:
        ap.error('--reps must be >= 1 and --warmup >= 0')
    opts.names = opts.scenario or list(SCENARIO_MAP)
    return opts

def main(argv):
    if argv[:1] == ['--wrap-aigit']:
        return wrap_aigit(argv[1:])
    opts = parse_args(argv)
    src, cmp_src = validate_bin_dir(opts.bin_dir), validate_bin_dir(opts.compare_bin_dir) if opts.compare_bin_dir else None
    modes, root = (['lib', 'no-lib'] if opts.git_mode == 'both' else [opts.git_mode]), tempfile.mkdtemp(prefix='land-opp-')
    try:
        results, cmp_results = {}, {}
        for m in modes:
            cur, base = run_mode(root, src, cmp_src, m, opts.names, opts.reps, opts.warmup)
            results[m] = cur
            if base:
                cmp_results[m] = base
        report = {'tool': 'landing_opportunities', 'timing_scope': TIMING_SCOPE, 'bin_dir': src, 'metadata': env_metadata(src),
                  'reps': opts.reps, 'warmup': opts.warmup, 'modes': results, 'observability': OBSERVABILITY}
        if cmp_src:
            report['compare'] = {'bin_dir': cmp_src, 'metadata': env_metadata(cmp_src), 'modes': cmp_results, 'delta': compare_modes(results, cmp_results)}
        text = json.dumps(report, indent=2, ensure_ascii=False) + '\n'
        Path(opts.out).write_text(text, encoding='utf-8') if opts.out else sys.stdout.write(text)
        return 0 if all(r['summary']['scenarios_all_passed'] for r in results.values()) else 1
    finally:
        print(f'kept {root}', file=sys.stderr) if opts.keep else shutil.rmtree(root, ignore_errors=True)

if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
