#!/usr/bin/env python3
"""Time aigit-agent hooks per tool call across built-in hosts and external adapters.

usage:
  hookbench.py <bin_dir> <out.json> [--host claude|codex|agy|dsh|demo]
               [--demo-program ABS_PATH] [--entry CMD_TEMPLATE]
               [--compare-host claude|codex|agy|dsh|demo]
               [--compare-bin-dir DIR] [--compare-entry CMD_TEMPLATE]
               [--files N,...] [--words N,...] [--reps N] [--warmup N]
"""
import argparse, json, math, os, re, shlex, shutil, statistics, subprocess, sys, tempfile, time

BUILTIN_HOSTS = ('claude', 'codex', 'agy', 'dsh')
ALL_HOSTS = BUILTIN_HOSTS + ('demo',)
DEFAULT_ENTRY = '{bin_dir}/aigit-agent hook {host} {event}'
CMD_TIMEOUT_S = 60
PRESERVED_ENV = (
    'LC_ALL', 'LANG', 'TZ', 'TERM', 'USER', 'LOGNAME',
    'LD_LIBRARY_PATH', 'DYLD_LIBRARY_PATH', 'AIGIT_NO_LIB',
    'SYSTEMROOT', 'COMSPEC', 'PATHEXT', 'WINDIR',
)
HOST_SPECS = {
    'claude': {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'codex':  {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'agy':    {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'dsh':    {'session_start': 'session-start', 'pre_tool': 'before-tool', 'post_edit': 'after-tool', 'post_read': 'after-tool'},
    'demo':   {'session_start': 'session_start', 'pre_tool': 'before_tool', 'post_edit': 'after_tool', 'post_read': 'after_tool'},
}
PID_LINE_RE = re.compile(r'^\s*(?:\[pid\s+(\d+)\]|(\d+))\s+(.*)$')
EXEC_OK_RE = re.compile(r'^(?:execve\(|execveat\([^,]+,\s*)"((?:\\.|[^"\\])*)",.*\)\s*=\s*0\s*$')
EXEC_UNFIN_RE = re.compile(r'^(?:execve\(|execveat\([^,]+,\s*)"((?:\\.|[^"\\])*)",.*<unfinished \.\.\.>\s*$')
EXEC_RESUMED_OK_RE = re.compile(r'^<\.\.\.\s+execve(?:at)?\s+resumed>.*\)\s*=\s*0\s*$')
EXEC_RESUMED_END_RE = re.compile(r'^<\.\.\.\s+execve(?:at)?\s+resumed>')

class BenchUsageError(ValueError): pass
class BenchFailure(RuntimeError): pass

def exe_name(name): return f'{name}.exe' if os.name == 'nt' else name

def append_text(path, text):
    with open(path, 'a', encoding='utf-8') as fh: fh.write(text)

def read_nonempty_lines(path):
    if not os.path.exists(path): return []
    with open(path, encoding='utf-8') as fh: return [ln.strip() for ln in fh if ln.strip()]

def validate_executable(path, label, require_abs=False):
    if require_abs and not os.path.isabs(path):
        raise BenchUsageError(f'{label} must be an absolute path: {path!r}')
    norm = os.path.abspath(path)
    if not os.path.isfile(norm) or not os.access(norm, os.X_OK):
        raise BenchUsageError(f'{label} missing or not executable: {norm}')
    return norm

def validate_bin_dir(path, label):
    norm = os.path.abspath(path)
    if not os.path.isdir(norm):
        raise BenchUsageError(f'{label} directory not found: {norm}')
    for name in ('aigit', 'aigit-agent'):
        validate_executable(os.path.join(norm, exe_name(name)), f'{label}/{exe_name(name)}')
    return norm

def make_sysbin(root, include_git=True):
    if os.name != 'posix':
        return None
    sysbin = os.path.join(root, 'sysbin' if include_git else 'sysbin-nogit')
    os.makedirs(sysbin, exist_ok=True)
    for tool in (('git', 'env', 'sh', 'python3') if include_git else ('env', 'sh', 'python3')):
        target = sys.executable if tool == 'python3' else shutil.which(tool)
        if not target:
            if tool in ('git', 'sh'):
                raise BenchUsageError(f'required system tool not found on PATH: {tool}')
            continue
        link = os.path.join(sysbin, tool)
        if not os.path.lexists(link):
            os.symlink(target, link)
    return sysbin

def make_env(bin_dir, home, sysbin=None, tmp_dir=None, extra=None):
    env = {k: os.environ[k] for k in PRESERVED_ENV if k in os.environ}
    base_path = sysbin if (os.name == 'posix' and sysbin) else os.environ.get('PATH', '')
    env.update(
        PATH=(bin_dir + os.pathsep + base_path) if bin_dir else base_path,
        HOME=home, GIT_CONFIG_GLOBAL=os.path.join(home, '.gitconfig'), GIT_CONFIG_NOSYSTEM='1',
        XDG_CONFIG_HOME=os.path.join(home, '.config'), XDG_DATA_HOME=os.path.join(home, '.local', 'share'),
        XDG_CACHE_HOME=os.path.join(home, '.cache'), XDG_STATE_HOME=os.path.join(home, '.local', 'state'),
    )
    if tmp_dir:
        env['TMPDIR'] = tmp_dir
    if bin_dir:
        env['AIGIT_EXE'] = os.path.join(bin_dir, exe_name('aigit'))
    if extra:
        env.update(extra)
    return env

def run(args, cwd, env, inp=None, check=True):
    try:
        res = subprocess.run(args, cwd=cwd, env=env, input=inp, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=CMD_TIMEOUT_S)
    except (OSError, subprocess.SubprocessError) as err:
        raise BenchFailure(f'command failed to execute {args!r}: {err}') from err
    if check and res.returncode != 0:
        raise BenchFailure(f'command exited {res.returncode}: {args!r}\nstdout: {res.stdout.strip()[:400]}\nstderr: {res.stderr.strip()[:400]}')
    return res

def build_payload(host, kind, w, file_path):
    event = HOST_SPECS[host][kind]
    if host in ('claude', 'codex'):
        p = {'session_id': 's1', 'transcript_path': '/dev/null', 'cwd': w, 'hook_event_name': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind in ('pre_tool', 'post_edit'):
            p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
        elif kind == 'post_read':
            p.update(tool_name=('Read' if host == 'claude' else 'read_file'), tool_input={'file_path': file_path}, tool_response={'success': True})
        return event, p
    if host == 'agy':
        p = {'conversationId': 's1', 'rootConversationId': 's1', 'cwd': w, 'hookEventName': event}
        if kind in ('pre_tool', 'post_edit'):
            p['toolCall'] = {'id': 'c1', 'name': 'edit_file', 'args': {'Path': file_path}}
            if kind == 'post_edit':
                p.update(result='ok', error='')
        elif kind == 'post_read':
            p['toolCall'] = {'id': 'c2', 'name': 'read_file', 'args': {'Path': file_path}}
            p.update(result='Showing lines 1-20 of 20\n', error='')
        return event, p
    if host == 'dsh':
        p = {'session_id': 's1', 'cwd': w, 'hook': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind in ('pre_tool', 'post_edit'):
            p.update(tool_name='edit', tool_input={'file_path': file_path})
            if kind == 'post_edit':
                p['tool_result'] = {'is_error': False}
        elif kind == 'post_read':
            p.update(tool_name='read', tool_input={'file_path': file_path}, tool_result={'is_error': False})
        return event, p
    p = {'hook': event, 'session': 's1', 'cwd': w}
    if kind == 'session_start':
        p['source'] = 'startup'
    elif kind == 'pre_tool':
        p.update(tool_name='edit', tool_input={'path': file_path})
    elif kind in ('post_edit', 'post_read'):
        p.update(tool_name=('edit' if kind == 'post_edit' else 'read'), tool_input={'path': file_path}, ok=True)
    return event, p

def entry_cmd(template, bin_dir, host, event, cwd, demo_program=None):
    if host == 'demo' and template is None:
        return [demo_program, 'hook', event]
    if template is None or template == DEFAULT_ENTRY:
        return [os.path.join(bin_dir, exe_name('aigit-agent')), 'hook', host, event]
    tokens = shlex.split(template)
    if not tokens:
        raise BenchUsageError('entry command template must not be empty')
    fields = {'bin_dir': bin_dir, 'host': host, 'event': event, 'cwd': cwd, 'program': demo_program or ''}
    return [tok.format(**fields) for tok in tokens]

def parse_json_obj(text, ctx):
    try:
        data = json.loads(text)
    except json.JSONDecodeError as err:
        raise BenchFailure(f'{ctx}: expected JSON object, got {text[:240]!r}: {err}') from err
    if not isinstance(data, dict):
        raise BenchFailure(f'{ctx}: expected JSON object, got {type(data).__name__}')
    return data

def assert_context_reply(host, obj, expected_event, ctx):
    if host in ('claude', 'codex'):
        hso = obj.get('hookSpecificOutput')
        ok = isinstance(hso, dict) and hso.get('hookEventName') == expected_event and bool(str(hso.get('additionalContext') or '').strip())
    elif host == 'agy':
        steps = obj.get('injectSteps')
        msg = steps[0].get('systemMessage', {}).get('systemMessage') if isinstance(steps, list) and steps and isinstance(steps[0], dict) else None
        ok = isinstance(msg, str) and bool(msg.strip())
    else:
        ok = obj.get('action') == 'context' and bool(str(obj.get('text') or '').strip())
    if not ok:
        raise BenchFailure(f'{ctx}: unexpected context reply: {obj!r}')

def verify_hook_result(host, kind, res, allow_context=False):
    ctx = f'{host}/{kind}'
    if res.returncode != 0:
        raise BenchFailure(f'{ctx}: exited {res.returncode}; stderr={res.stderr.strip()[:300]!r}')
    if res.stderr.strip():
        raise BenchFailure(f'{ctx}: unexpected stderr: {res.stderr.strip()[:300]!r}')
    out = res.stdout.strip()
    if kind == 'session_start':
        if not out:
            raise BenchFailure(f'{ctx}: expected opening context output, got empty stdout')
        assert_context_reply(host, parse_json_obj(out, ctx), 'SessionStart', ctx)
        return True
    if kind == 'pre_tool':
        if host == 'agy':
            if parse_json_obj(out, ctx) != {'decision': 'allow'}:
                raise BenchFailure(f'{ctx}: expected {{"decision":"allow"}}, got {out[:240]!r}')
        elif out:
            raise BenchFailure(f'{ctx}: expected empty stdout for BeforeTool short-circuit, got {out[:240]!r}')
        return False
    if host == 'agy':
        if parse_json_obj(out, ctx) != {}:
            raise BenchFailure(f'{ctx}: expected {{}} for agy {kind}, got {out[:240]!r}')
        return False
    if not out:
        return False
    if not allow_context:
        raise BenchFailure(f'{ctx}: unexpected stdout when no context expected: {out[:240]!r}')
    assert_context_reply(host, parse_json_obj(out, ctx), 'PostToolUse', ctx)
    return True

def write_posix_script(path, body):
    with open(path, 'w', encoding='utf-8') as fh:
        fh.write(body)
    os.chmod(path, 0o755)

def make_counting_bins(real_bins, count_bins):
    if os.name != 'posix':
        return None, 'POSIX shims unavailable on non-POSIX platform'
    real_sh, real_git = shutil.which('sh'), shutil.which('git')
    if not real_sh or not real_git:
        return None, f'missing {"sh" if not real_sh else "git"} for counting shims'
    os.makedirs(count_bins, exist_ok=True)
    targets = {'aigit': os.path.join(real_bins, 'aigit'), 'aigit-agent': os.path.join(real_bins, 'aigit-agent'), 'git': real_git}
    for name, target in targets.items():
        write_posix_script(
            os.path.join(count_bins, name),
            f'#!/bin/sh\nif [ -n "$HOOKBENCH_PROC_LOG" ]; then printf "%s\\n" {shlex.quote(name)} >> "$HOOKBENCH_PROC_LOG"; fi\nexec {shlex.quote(target)} "$@"\n',
        )
    return count_bins, None

def make_trap_bins(trap_bins):
    if os.name != 'posix' or not shutil.which('sh'):
        return None
    os.makedirs(trap_bins, exist_ok=True)
    for name in ('aigit-agent', 'aigit', 'git'):
        write_posix_script(
            os.path.join(trap_bins, name),
            f'#!/bin/sh\nif [ -n "$HOOKBENCH_TRAP_LOG" ]; then printf "%s\\n" {shlex.quote(name)} >> "$HOOKBENCH_TRAP_LOG"; fi\n'
            f'printf "hookbench trap: unexpected %s launch during BeforeTool short-circuit\\n" {shlex.quote(name)} >&2\nexit 97\n',
        )
    return trap_bins

def parse_strace_execve(text, ignore_agent_real=None):
    all_pids, pending = set(), {}
    roles = {'aigit_agent': set(), 'aigit': set(), 'git': set()}
    def record(pid, raw_path):
        path = raw_path.replace('\\"', '"').replace('\\\\', '\\')
        all_pids.add(pid)
        if ignore_agent_real and os.path.realpath(path) == ignore_agent_real:
            return
        base = os.path.basename(path)
        key = 'aigit_agent' if base == 'aigit-agent' else (base if base in ('aigit', 'git') else None)
        if key:
            roles[key].add(pid)
    for line in text.splitlines():
        m_pid = PID_LINE_RE.match(line)
        pid = (m_pid.group(1) or m_pid.group(2)) if m_pid else 'main'
        body = m_pid.group(3) if m_pid else line.strip()
        if (m := EXEC_OK_RE.match(body)):
            record(pid, m.group(1))
        elif (m := EXEC_UNFIN_RE.match(body)):
            pending[pid] = m.group(1)
        elif EXEC_RESUMED_OK_RE.match(body):
            if (raw := pending.pop(pid, None)) is not None:
                record(pid, raw)
        elif EXEC_RESUMED_END_RE.match(body):
            pending.pop(pid, None)
    return all_pids, roles

def probe_strace(root):
    if os.name != 'posix':
        return None, 'strace not available on non-POSIX platform'
    strace_bin = shutil.which('strace')
    if not strace_bin:
        return None, 'strace not found on PATH'
    probe_log = os.path.join(root, 'strace-probe.log')
    try:
        res = subprocess.run([strace_bin, '-f', '-qq', '-s', '4096', '-e', 'trace=execve,execveat', '-o', probe_log, '--', sys.executable, '-c', 'pass'], capture_output=True, text=True, timeout=15)
    except (OSError, subprocess.SubprocessError) as err:
        return None, f'strace probe failed: {err}'
    if res.returncode != 0 or not os.path.isfile(probe_log):
        return None, f'strace probe unusable: {res.stderr.strip() or f"exit {res.returncode}"}'
    with open(probe_log, encoding='utf-8', errors='replace') as fh:
        all_pids, _ = parse_strace_execve(fh.read())
    os.remove(probe_log)
    return (strace_bin, None) if all_pids else (None, 'strace probe recorded no execve events')

def proc_dict(available, method, reason, n_agent=None, extra_base=None, n_aigit=None, n_git=None, total=None):
    return {'available': available, 'method': method, 'reason': reason, 'entry': 1, 'aigit_agent': n_agent, 'extra_base': extra_base, 'aigit': n_aigit, 'git': n_git, 'total': total}

def scene(root, bins, env, nfiles, nwords, demo_program=None):
    base = tempfile.mkdtemp(dir=root)
    repo = os.path.join(base, 'repo')
    os.makedirs(os.path.join(repo, 'src'))
    for gargs in (['git', 'init', '-q', '-b', 'main'], ['git', 'config', 'user.name', 't'], ['git', 'config', 'user.email', 't@e']):
        run(gargs, repo, env)
    for i in range(nfiles):
        with open(os.path.join(repo, 'src', f'm{i}.txt'), 'w', encoding='utf-8') as fh:
            fh.write(f'line {i}\n' * 20)
    run(['git', 'add', '.'], repo, env)
    run(['git', 'commit', '-qm', 'init'], repo, env)
    aigit_bin = os.path.join(bins, exe_name('aigit'))
    run([aigit_bin, 'init'], repo, env)
    if demo_program is not None:
        run(['git', 'config', '--local', 'aigit-agent.host.demo.path', demo_program], repo, env)
    run([aigit_bin, 'connect', '../w'], repo, env)
    w = os.path.join(base, 'w')
    for i in range(nwords):
        run([aigit_bin, '-C', w, 'agent', 'tell', '--key', f'k{i}', '--path', f'src/m{(i + 1) % nfiles}.txt', '--text', f'note {i}'], w, env)
    return w

def stats(xs, procs, short_circuit_check=None):
    xs = sorted(xs)
    pct = lambda q: round(xs[max(0, min(len(xs) - 1, math.ceil(len(xs) * q) - 1))], 1)
    out = {'samples': len(xs), 'median_ms': round(statistics.median(xs), 1), 'p90_ms': pct(0.90), 'p95_ms': pct(0.95), 'max_ms': round(xs[-1], 1), 'procs': procs}
    if short_circuit_check is not None:
        out['short_circuit_check'] = short_circuit_check
    return out

def verify_short_circuit(root, spec, bins, trap_bins, sysbin_no_git, home, tmp_dir, w, file_path):
    host = spec['host']
    event, body = build_payload(host, 'pre_tool', w, file_path)
    cmd = entry_cmd(spec['entry'], bins, host, event, w, spec['demo_program'])
    trap_log = os.path.join(home, 'short-circuit-trap.log')
    if os.path.exists(trap_log):
        os.remove(trap_log)
    if trap_bins:
        extra = {'HOOKBENCH_TRAP_LOG': trap_log, 'AIGIT_AGENT_BIN': os.path.join(trap_bins, 'aigit-agent'), 'AIGIT_EXE': os.path.join(trap_bins, 'aigit')}
        benv, method = make_env(trap_bins, home, sysbin=sysbin_no_git, tmp_dir=tmp_dir, extra=extra), 'blocked_base_trap'
    else:
        missing = os.path.join(root, 'must-not-run-base')
        benv, method = make_env('', home, sysbin=None, tmp_dir=tmp_dir, extra={'AIGIT_AGENT_BIN': missing, 'AIGIT_EXE': missing}), 'blocked_base_env'
    res = run(cmd, w, benv, json.dumps(body), check=False)
    trapped = read_nonempty_lines(trap_log)
    if trapped:
        raise BenchFailure(f'{host}/pre_tool short-circuit violated: trapped launches {trapped}')
    verify_hook_result(host, 'pre_tool', res, allow_context=False)
    return {'ok': True, 'method': method, 'trapped': []}

def count_via_strace(strace_bin, cmd, w, env, payload, host, kind, allow_ctx, entry_is_agent, demo_real, tlog):
    if os.path.exists(tlog):
        os.remove(tlog)
    res = run([strace_bin, '-f', '-qq', '-s', '4096', '-e', 'trace=execve,execveat', '-o', tlog, '--', *cmd], w, env, payload, check=False)
    verify_hook_result(host, kind, res, allow_context=allow_ctx)
    if not os.path.isfile(tlog):
        return proc_dict(False, None, 'strace did not produce trace log')
    with open(tlog, encoding='utf-8', errors='replace') as fh:
        all_pids, roles = parse_strace_execve(fh.read(), ignore_agent_real=demo_real)
    if not all_pids:
        return proc_dict(False, None, 'strace recorded no execve events')
    n_agent, n_aigit, n_git = len(roles['aigit_agent']), len(roles['aigit']), len(roles['git'])
    return proc_dict(True, 'strace', None, n_agent, max(0, n_agent - 1) if entry_is_agent else n_agent, n_aigit, n_git, len(all_pids))

def count_via_shims(spec, count_bins, strace_err, sysbin, home, tmp_dir, w, event, payload, kind, allow_ctx, entry_is_agent):
    host = spec['host']
    cmd_cnt = entry_cmd(spec['entry'], count_bins, host, event, w, spec['demo_program'])
    if entry_is_agent and os.path.realpath(cmd_cnt[0]) != os.path.realpath(os.path.join(count_bins, 'aigit-agent')):
        return proc_dict(False, None, f'{strace_err}; shims cannot observe entry outside bin_dir ({cmd_cnt[0]})')
    log_path = os.path.join(home, f'procs-{kind}.log')
    if os.path.exists(log_path):
        os.remove(log_path)
    cenv = make_env(count_bins, home, sysbin=sysbin, tmp_dir=tmp_dir, extra={'HOOKBENCH_PROC_LOG': log_path})
    res = run(cmd_cnt, w, cenv, payload, check=False)
    verify_hook_result(host, kind, res, allow_context=allow_ctx)
    counts = {'aigit_agent': 0, 'aigit': 0, 'git': 0}
    for name in read_nonempty_lines(log_path):
        key = 'aigit_agent' if name == 'aigit-agent' else (name if name in counts else None)
        if key:
            counts[key] += 1
    if entry_is_agent and counts['aigit_agent'] == 0:
        return proc_dict(False, None, f'{strace_err}; counting shim did not observe aigit-agent entry')
    extra_base = max(0, counts['aigit_agent'] - 1) if entry_is_agent else counts['aigit_agent']
    total = (0 if entry_is_agent else 1) + counts['aigit_agent'] + counts['aigit'] + counts['git']
    return proc_dict(True, 'shims', None, counts['aigit_agent'], extra_base, counts['aigit'], counts['git'], total)

def count_hook_procs(spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir, kind, w, file_path, allow_ctx):
    host = spec['host']
    event, body = build_payload(host, kind, w, file_path)
    payload = json.dumps(body)
    cmd_bins = entry_cmd(spec['entry'], bins, host, event, w, spec['demo_program'])
    entry_is_agent = (host != 'demo') and os.path.basename(cmd_bins[0]) in ('aigit-agent', 'aigit-agent.exe')
    demo_real = os.path.realpath(spec['demo_program']) if spec['demo_program'] else None
    if strace_bin:
        env = make_env(bins, home, sysbin=sysbin, tmp_dir=tmp_dir)
        return count_via_strace(strace_bin, cmd_bins, w, env, payload, host, kind, allow_ctx, entry_is_agent, demo_real, os.path.join(home, f'strace-{kind}.log'))
    if count_bins:
        return count_via_shims(spec, count_bins, strace_err, sysbin, home, tmp_dir, w, event, payload, kind, allow_ctx, entry_is_agent)
    return proc_dict(False, None, '; '.join(r for r in (strace_err, shim_err) if r) or 'process counting unavailable')

def verify_scene_state(bins, env, host, w, nfiles, nwords, delivered_ctx):
    res = run([os.path.join(bins, exe_name('aigit')), '-C', w, 'agent', 'status', '--json'], w, env)
    st = parse_json_obj(res.stdout, f'{host}/agent status')
    if st.get('ok') is not True:
        raise BenchFailure(f'{host}: aigit agent status returned ok={st.get("ok")!r}')
    w_real = os.path.realpath(w)
    entry = next((d for d in st.get('dirs', []) if isinstance(d, dict) and os.path.realpath(d.get('dir', '')) == w_real), None)
    if entry is None or entry.get('session') != 's1':
        raise BenchFailure(f'{host}: missing workdir or session mismatch in status: {entry!r}')
    for k in ('request_error', 'read_error', 'wrote_error'):
        if entry.get(k) is not None:
            raise BenchFailure(f'{host}: status reported {k}={entry.get(k)!r}')
    for field in ('wrote', 'read'):
        if 'src/m0.txt' not in (entry.get(field) or []):
            raise BenchFailure(f'{host}: src/m0.txt missing from status.{field}: {entry.get(field)!r}')
    if nwords == 0 and entry.get('held'):
        raise BenchFailure(f'{host}: expected empty held list when words=0, got {entry.get("held")!r}')
    if any((i + 1) % nfiles == 0 for i in range(nwords)) and host != 'agy' and not delivered_ctx:
        raise BenchFailure(f'{host}: expected note delivery context on src/m0.txt (files={nfiles}, words={nwords})')

def assert_proc_invariants(host, p_pre, p_edit, p_read):
    if p_pre['available']:
        if p_pre['extra_base'] != 0 or (host == 'demo' and p_pre['aigit_agent'] != 0):
            raise BenchFailure(f'{host}/pre_tool: extra_base={p_pre["extra_base"]} aigit_agent={p_pre["aigit_agent"]}, expected 0')
        if p_pre['aigit'] != 0 or p_pre['git'] != 0:
            raise BenchFailure(f'{host}/pre_tool: unexpected aigit={p_pre["aigit"]} git={p_pre["git"]}')
    if host == 'demo':
        for kind, p in (('post_edit', p_edit), ('post_read', p_read)):
            if p['available'] and p['aigit_agent'] < 1:
                raise BenchFailure(f'demo/{kind}: expected >=1 aigit-agent launch, got {p["aigit_agent"]}')

def run_entry(root, spec, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, reps, warmup):
    label, host = spec['label'], spec['host']
    bins, home, tmp_dir = (os.path.join(root, f'{p}-{label}') for p in ('bin', 'home', 'tmp'))
    os.makedirs(bins, exist_ok=True)
    for name in ('aigit', 'aigit-agent'):
        shutil.copy2(os.path.join(spec['bin_dir'], exe_name(name)), os.path.join(bins, exe_name(name)))
    os.makedirs(home, exist_ok=True)
    os.makedirs(tmp_dir, exist_ok=True)
    count_bins, shim_err = (None, None) if strace_bin else make_counting_bins(bins, os.path.join(root, f'count-{label}'))
    trap_bins = make_trap_bins(os.path.join(root, f'trap-{label}'))
    env = make_env(bins, home, sysbin=sysbin, tmp_dir=tmp_dir)

    def invoke(kind, w, file_path, allow_ctx=False):
        event, body = build_payload(host, kind, w, file_path)
        cmd = entry_cmd(spec['entry'], bins, host, event, w, spec['demo_program'])
        inp = json.dumps(body)
        t0 = time.perf_counter()
        res = run(cmd, w, env, inp, check=False)
        ms = (time.perf_counter() - t0) * 1000.0
        return ms, verify_hook_result(host, kind, res, allow_context=allow_ctx)

    rows = []
    for nf in files_list:
        for nw in words_list:
            w = scene(root, bins, env, nf, nw, demo_program=spec['demo_program'] if host == 'demo' else None)
            f, allow_ctx, delivered_ctx = os.path.join(w, 'src', 'm0.txt'), nw > 0, False
            invoke('session_start', w, f, allow_ctx=True)
            for i in range(warmup):
                invoke('pre_tool', w, f)
                append_text(f, f'warm {i}\n')
                delivered_ctx |= invoke('post_edit', w, f, allow_ctx)[1] | invoke('post_read', w, f, allow_ctx)[1]
            pre, post_e, post_r = [], [], []
            for i in range(reps):
                pre.append(invoke('pre_tool', w, f)[0])
                append_text(f, f'edit {i}\n')
                ms_e, d1 = invoke('post_edit', w, f, allow_ctx)
                ms_r, d2 = invoke('post_read', w, f, allow_ctx)
                post_e.append(ms_e)
                post_r.append(ms_r)
                delivered_ctx |= d1 | d2
            sc = verify_short_circuit(root, spec, bins, trap_bins, sysbin_no_git, home, tmp_dir, w, f)
            p_pre = count_hook_procs(spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir, 'pre_tool', w, f, False)
            append_text(f, 'count\n')
            p_edit = count_hook_procs(spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir, 'post_edit', w, f, allow_ctx)
            p_read = count_hook_procs(spec, bins, count_bins, shim_err, strace_bin, strace_err, sysbin, home, tmp_dir, 'post_read', w, f, allow_ctx)
            assert_proc_invariants(host, p_pre, p_edit, p_read)
            verify_scene_state(bins, env, host, w, nf, nw, delivered_ctx)
            row = {'files': nf, 'words': nw, 'pre_tool': stats(pre, p_pre, short_circuit_check=sc), 'post_edit': stats(post_e, p_edit), 'post_read': stats(post_r, p_read)}
            print(json.dumps({'label': label, 'host': host, **row}), flush=True)
            rows.append(row)
    return rows

def diff_procs(cur_p, base_p):
    if not (cur_p.get('available') and base_p.get('available')):
        reason = '; '.join(r for r in (cur_p.get('reason'), base_p.get('reason')) if r) or 'process counts unavailable'
        return {'available': False, 'reason': reason, 'aigit_agent_diff': None, 'extra_base_diff': None, 'aigit_diff': None, 'git_diff': None, 'total_diff': None}
    return {'available': True, 'reason': None, **{f'{k}_diff': cur_p[k] - base_p[k] for k in ('aigit_agent', 'extra_base', 'aigit', 'git', 'total')}}

def compare_rows(current, baseline):
    diffs = []
    for cur, base in zip(current, baseline):
        entry = {'files': cur['files'], 'words': cur['words']}
        for metric in ('pre_tool', 'post_edit', 'post_read'):
            c, b = cur[metric], base[metric]
            med_d, p95_d = round(c['median_ms'] - b['median_ms'], 1), round(c['p95_ms'] - b['p95_ms'], 1)
            entry[metric] = {
                'median_ms_diff': med_d, 'median_pct': round((med_d / b['median_ms']) * 100.0, 1) if b['median_ms'] else None,
                'p95_ms_diff': p95_d, 'p95_pct': round((p95_d / b['p95_ms']) * 100.0, 1) if b['p95_ms'] else None,
                'procs_diff': diff_procs(c['procs'], b['procs']),
            }
        diffs.append(entry)
    return diffs

def parse_int_list(raw, flag, minimum):
    parts = [p.strip() for p in raw.split(',') if p.strip()]
    if not parts:
        raise BenchUsageError(f'{flag} must not be empty')
    try:
        vals = [int(p) for p in parts]
    except ValueError as err:
        raise BenchUsageError(f'{flag} must be comma-separated integers: {raw!r}') from err
    if any(v < minimum for v in vals):
        raise BenchUsageError(f'{flag} values must be >= {minimum}: {vals!r}')
    return vals

def resolve_plan(args):
    if args.reps < 1 or args.warmup < 0:
        raise BenchUsageError('--reps must be >= 1 and --warmup must be >= 0')
    files_list, words_list = parse_int_list(args.files, '--files', 1), parse_int_list(args.words, '--words', 0)
    src = validate_bin_dir(args.bin_dir, 'bin_dir')
    cmp_bin = validate_bin_dir(args.compare_bin_dir, 'compare_bin_dir') if args.compare_bin_dir else src
    demo_prog = validate_executable(args.demo_program, '--demo-program', require_abs=True) if args.demo_program else None
    if args.compare_host is not None:
        cur_host, cmp_host = args.host, args.compare_host
    elif demo_prog is not None and args.host != 'demo':
        if args.entry is not None:
            raise BenchUsageError('--entry cannot be combined with shorthand --demo-program comparison; pass --host demo or --compare-host')
        cur_host, cmp_host = 'demo', args.host
    else:
        cur_host = args.host
        cmp_host = args.host if (args.compare_bin_dir or args.compare_entry) else None
    if (cur_host == 'demo' or cmp_host == 'demo') and demo_prog is None:
        raise BenchUsageError('--demo-program (absolute path) is required when benchmarking host demo')
    if demo_prog is not None and cur_host != 'demo' and cmp_host != 'demo':
        raise BenchUsageError('--demo-program is only used when host or compare-host is demo')
    mk = lambda lbl, bd, h, e: {'label': lbl, 'bin_dir': bd, 'host': h, 'entry': e if e is not None else (None if h == 'demo' else DEFAULT_ENTRY), 'demo_program': demo_prog if h == 'demo' else None}
    return mk('current', src, cur_host, args.entry), (mk('baseline', cmp_bin, cmp_host, args.compare_entry) if cmp_host else None), files_list, words_list

def entry_display(spec):
    return spec['entry'] if spec['entry'] is not None else f'{spec["demo_program"]} hook {{event}}'

def write_report(path, obj):
    os.makedirs(os.path.dirname(os.path.abspath(path)) or '.', exist_ok=True)
    with open(path, 'w', encoding='utf-8') as fh: json.dump(obj, fh, indent=1, ensure_ascii=False)

def main():
    ap = argparse.ArgumentParser(description='Benchmark built-in and external aigit-agent hooks.')
    ap.add_argument('bin_dir', help='Directory containing aigit and aigit-agent executables')
    ap.add_argument('out', help='Output JSON report path')
    ap.add_argument('--host', choices=ALL_HOSTS, default='claude')
    ap.add_argument('--demo-program', default=None, help='Absolute path to external demo host adapter executable')
    ap.add_argument('--entry', default=None, help='Custom command template (default: built-in aigit-agent hook)')
    ap.add_argument('--compare-host', choices=ALL_HOSTS, default=None, help='Baseline host for comparison')
    ap.add_argument('--compare-bin-dir', default=None, help='Baseline bin_dir for comparison')
    ap.add_argument('--compare-entry', default=None, help='Baseline command template for comparison')
    ap.add_argument('--files', default='10,2000')
    ap.add_argument('--words', default='0,200')
    ap.add_argument('--reps', type=int, default=30)
    ap.add_argument('--warmup', type=int, default=2)
    args = ap.parse_args()
    try:
        current, baseline, files_list, words_list = resolve_plan(args)
    except BenchUsageError as err:
        sys.stderr.write(f'hookbench: {err}\n')
        return 2
    root = tempfile.mkdtemp(prefix='hookbench-')
    try:
        sysbin, sysbin_no_git = make_sysbin(root, True), make_sysbin(root, False)
        strace_bin, strace_err = probe_strace(root)
        rows = run_entry(root, current, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args.reps, args.warmup)
        report = {
            'ok': True, 'bin_dir': current['bin_dir'], 'host': current['host'],
            'entry': entry_display(current), 'reps': args.reps, 'warmup': args.warmup,
            'proc_method': 'strace' if strace_bin else ('shims' if os.name == 'posix' else None),
            'rows': rows,
        }
        if current['demo_program']:
            report['program'] = current['demo_program']
        if strace_err:
            report['proc_note'] = strace_err
        if baseline is not None:
            cmp_rows = run_entry(root, baseline, sysbin, sysbin_no_git, strace_bin, strace_err, files_list, words_list, args.reps, args.warmup)
            cmp_obj = {'bin_dir': baseline['bin_dir'], 'host': baseline['host'], 'entry': entry_display(baseline), 'rows': cmp_rows, 'delta': compare_rows(rows, cmp_rows)}
            if baseline['demo_program']:
                cmp_obj['program'] = baseline['demo_program']
            report['compare'] = cmp_obj
        write_report(args.out, report)
        return 0
    except BenchUsageError as err:
        sys.stderr.write(f'hookbench: {err}\n')
        return 2
    except BenchFailure as err:
        fail = {'ok': False, 'bin_dir': current['bin_dir'], 'host': current['host'], 'entry': entry_display(current), 'error': str(err)}
        if current['demo_program']:
            fail['program'] = current['demo_program']
        write_report(args.out, fail)
        sys.stderr.write(f'hookbench FAILED: {err}\n')
        return 1
    finally:
        shutil.rmtree(root, ignore_errors=True)

if __name__ == '__main__':
    sys.exit(main())
