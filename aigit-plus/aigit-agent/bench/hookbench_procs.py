"""Process isolation, strace/shim counting, trap checks, and environment metadata for hookbench."""

import datetime, json, os, platform as py_platform, re, shlex, shutil, subprocess, sys

CMD_TIMEOUT_S = 60
PRESERVED_ENV = (
    'LC_ALL', 'LANG', 'TZ', 'TERM', 'USER', 'LOGNAME',
    'LD_LIBRARY_PATH', 'DYLD_LIBRARY_PATH', 'AIGIT_NO_LIB',
    'SYSTEMROOT', 'COMSPEC', 'PATHEXT', 'WINDIR',
)
BUNDLED_ADAPTERS = ('agy', 'claude', 'codex', 'dsh')
EXTERNAL_HOSTS = BUNDLED_ADAPTERS + ('demo', 'claude-code')
AIGIT_REQUIRED_METRICS = frozenset({'post_edit', 'sub_post_edit_first', 'sub_post_edit_cached', 'sub_stop'})
PID_LINE_RE = re.compile(r'^\s*(?:\[pid\s+(\d+)\]|(\d+))\s+(.*)$')
EXEC_OK_RE = re.compile(r'^(?:execve\(|execveat\([^,]+,\s*)"((?:\\.|[^"\\])*)",.*\)\s*=\s*0\s*$')
EXEC_UNFIN_RE = re.compile(r'^(?:execve\(|execveat\([^,]+,\s*)"((?:\\.|[^"\\])*)",.*<unfinished \.\.\.>\s*$')
EXEC_RESUMED_OK_RE = re.compile(r'^<\.\.\.\s+execve(?:at)?\s+resumed>.*\)\s*=\s*0\s*$')
EXEC_RESUMED_END_RE = re.compile(r'^<\.\.\.\s+execve(?:at)?\s+resumed>')


class BenchUsageError(ValueError):
    pass


class BenchFailure(RuntimeError):
    pass


def exe_name(name):
    return f'{name}.exe' if os.name == 'nt' else name


def append_text(path, text):
    with open(path, 'a', encoding='utf-8') as fh:
        fh.write(text)


def read_nonempty_lines(path):
    if not os.path.exists(path):
        return []
    with open(path, encoding='utf-8') as fh:
        return [ln.strip() for ln in fh if ln.strip()]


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
    tools = ('git', 'env', 'sh', 'python3') if include_git else ('env', 'sh', 'python3')
    for tool in tools:
        target = sys.executable if tool == 'python3' else shutil.which(tool)
        if not target:
            if tool in ('git', 'sh'):
                raise BenchUsageError(f'required system tool not found on PATH: {tool}')
            continue
        link = os.path.join(sysbin, tool)
        if not os.path.lexists(link):
            os.symlink(target, link)
    return sysbin


def make_env(bin_dir, home, sysbin=None, tmp_dir=None, extra=None, git_mode=None):
    env = {k: os.environ[k] for k in PRESERVED_ENV if k in os.environ}
    if git_mode == 'lib':
        env.pop('AIGIT_NO_LIB', None)
    elif git_mode == 'no_lib':
        env['AIGIT_NO_LIB'] = '1'
    base_path = sysbin if (os.name == 'posix' and sysbin) else os.environ.get('PATH', '')
    env.update(
        PATH=(bin_dir + os.pathsep + base_path) if bin_dir else base_path,
        HOME=home, GIT_CONFIG_GLOBAL=os.path.join(home, '.gitconfig'), GIT_CONFIG_NOSYSTEM='1',
        GIT_TERMINAL_PROMPT='0',
        XDG_CONFIG_HOME=os.path.join(home, '.config'), XDG_DATA_HOME=os.path.join(home, '.local', 'share'),
        XDG_CACHE_HOME=os.path.join(home, '.cache'), XDG_STATE_HOME=os.path.join(home, '.local', 'state'),
    )
    if tmp_dir:
        env['TMPDIR'] = tmp_dir
        env['PYTHONPYCACHEPREFIX'] = os.path.join(tmp_dir, 'pycache')
    if bin_dir:
        env['AIGIT_EXE'] = os.path.join(bin_dir, exe_name('aigit'))
        # Keep the host on the measured side, including the counting shims.
        env['AIGIT_AGENT_BIN'] = os.path.join(bin_dir, exe_name('aigit-agent'))
    if extra:
        env.update(extra)
    return env


def run(args, cwd, env, inp=None, check=True):
    try:
        res = subprocess.run(
            args, cwd=cwd, env=env, input=inp,
            capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=CMD_TIMEOUT_S,
        )
    except (OSError, subprocess.SubprocessError) as err:
        raise BenchFailure(f'command failed to execute {args!r}: {err}') from err
    if check and res.returncode != 0:
        raise BenchFailure(
            f'command exited {res.returncode}: {args!r}\n'
            f'stdout: {res.stdout.strip()[:400]}\nstderr: {res.stderr.strip()[:400]}'
        )
    return res


def parse_json_obj(text, ctx):
    try:
        data = json.loads(text)
    except json.JSONDecodeError as err:
        raise BenchFailure(f'{ctx}: expected JSON object, got {text[:240]!r}: {err}') from err
    if not isinstance(data, dict):
        raise BenchFailure(f'{ctx}: expected JSON object, got {type(data).__name__}')
    return data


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
    targets = {
        'aigit': os.path.join(real_bins, 'aigit'),
        'aigit-agent': os.path.join(real_bins, 'aigit-agent'),
        'git': real_git,
    }
    for name, target in targets.items():
        write_posix_script(
            os.path.join(count_bins, name),
            f'#!/bin/sh\nif [ -n "$HOOKBENCH_PROC_LOG" ]; then printf "%s\\n" {shlex.quote(name)} >> "$HOOKBENCH_PROC_LOG"; fi\n'
            f'exec {shlex.quote(target)} "$@"\n',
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


def prepare_side_runtime(root, spec, strace_bin, shared_bins=None):
    label = spec['label']
    bins = shared_bins or os.path.join(root, f'bin-{label}')
    if not shared_bins:
        os.makedirs(bins, exist_ok=True)
        for name in ('aigit', 'aigit-agent'):
            shutil.copy2(os.path.join(spec['bin_dir'], exe_name(name)), os.path.join(bins, exe_name(name)))
    program = spec['program']
    if (
        spec['host'] in BUNDLED_ADAPTERS
        and program
        and os.path.dirname(os.path.abspath(program)) == os.path.abspath(spec['bin_dir'])
    ):
        dst = os.path.join(bins, os.path.basename(program))
        if not os.path.exists(dst):
            shutil.copy2(program, dst)
        program = dst
    count_bins, shim_err = (None, None) if strace_bin else make_counting_bins(bins, os.path.join(root, f'count-{label}'))
    trap_bins = make_trap_bins(os.path.join(root, f'trap-{label}'))
    return {'bins': bins, 'program': program, 'count_bins': count_bins, 'shim_err': shim_err, 'trap_bins': trap_bins}


def parse_strace_execve(text, ignore_agent_real=None):
    all_pids, pending = set(), {}
    roles = {'aigit_agent': set(), 'aigit': set(), 'git': set()}

    def record(pid, raw_path):
        path = raw_path.replace('\\"', '"').replace('\\\\', '\\')
        all_pids.add(pid)
        if ignore_agent_real and os.path.isabs(path) and os.path.realpath(path) == ignore_agent_real:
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
        res = subprocess.run(
            [strace_bin, '-f', '-qq', '-s', '4096', '-e', 'trace=execve,execveat', '-o', probe_log, '--', sys.executable, '-c', 'pass'],
            capture_output=True, text=True, timeout=15,
        )
    except (OSError, subprocess.SubprocessError) as err:
        return None, f'strace probe failed: {err}'
    if res.returncode != 0 or not os.path.isfile(probe_log):
        return None, f'strace probe unusable: {res.stderr.strip() or f"exit {res.returncode}"}'
    with open(probe_log, encoding='utf-8', errors='replace') as fh:
        all_pids, _ = parse_strace_execve(fh.read())
    os.remove(probe_log)
    return (strace_bin, None) if all_pids else (None, 'strace probe recorded no execve events')


def proc_dict(
    available, method, reason, n_agent=None, extra_base=None, n_aigit=None, n_git=None,
    total=None, entry_is_agent=None,
):
    return {
        'available': available, 'method': method, 'reason': reason, 'entry': 1,
        'aigit_agent': n_agent, 'extra_base': extra_base, 'aigit': n_aigit, 'git': n_git, 'total': total,
        'entry_is_agent': entry_is_agent,
    }


def verify_short_circuit_cmd(root, host, kind, cmd, body, trap_bins, sysbin_no_git, home, tmp_dir, w, git_mode, verify_fn):
    trap_log = os.path.join(home, f'short-circuit-trap-{kind}.log')
    if os.path.exists(trap_log):
        os.remove(trap_log)
    if trap_bins:
        extra = {
            'HOOKBENCH_TRAP_LOG': trap_log,
            'AIGIT_AGENT_BIN': os.path.join(trap_bins, 'aigit-agent'),
            'AIGIT_EXE': os.path.join(trap_bins, 'aigit'),
        }
        benv = make_env(trap_bins, home, sysbin=sysbin_no_git, tmp_dir=tmp_dir, extra=extra, git_mode=git_mode)
        method = 'blocked_base_trap'
    else:
        missing = os.path.join(root, 'must-not-run-base')
        benv = make_env('', home, sysbin=None, tmp_dir=tmp_dir, extra={'AIGIT_AGENT_BIN': missing, 'AIGIT_EXE': missing}, git_mode=git_mode)
        method = 'blocked_base_env'
    res = run(cmd, w, benv, json.dumps(body), check=False)
    trapped = read_nonempty_lines(trap_log)
    if trapped:
        raise BenchFailure(f'{host}/{kind} short-circuit violated: trapped launches {trapped}')
    verify_fn(host, kind, res, allow_context=False)
    return {'ok': True, 'method': method, 'trapped': []}


def count_via_strace(strace_bin, cmd, w, env, payload, host, kind, allow_ctx, entry_is_agent, ext_real, tlog, verify_fn):
    if os.path.exists(tlog):
        os.remove(tlog)
    res = run([strace_bin, '-f', '-qq', '-s', '4096', '-e', 'trace=execve,execveat', '-o', tlog, '--', *cmd], w, env, payload, check=False)
    verify_fn(host, kind, res, allow_context=allow_ctx)
    if not os.path.isfile(tlog):
        return proc_dict(False, None, 'strace did not produce trace log', entry_is_agent=entry_is_agent)
    with open(tlog, encoding='utf-8', errors='replace') as fh:
        all_pids, roles = parse_strace_execve(fh.read(), ignore_agent_real=ext_real)
    if not all_pids:
        return proc_dict(False, None, 'strace recorded no execve events', entry_is_agent=entry_is_agent)
    n_agent, n_aigit, n_git = len(roles['aigit_agent']), len(roles['aigit']), len(roles['git'])
    if entry_is_agent and n_agent == 0:
        return proc_dict(False, None, 'strace did not observe aigit-agent entry', entry_is_agent=entry_is_agent)
    extra_base = max(0, n_agent - 1) if entry_is_agent else n_agent
    return proc_dict(
        True, 'strace', None, n_agent, extra_base, n_aigit, n_git, len(all_pids), entry_is_agent,
    )


def count_via_shims(cmd_cnt, count_bins, strace_err, sysbin, home, tmp_dir, w, payload, host, kind, allow_ctx, entry_is_agent, git_mode, verify_fn, bins=None):
    if entry_is_agent and os.path.realpath(cmd_cnt[0]) != os.path.realpath(os.path.join(count_bins, 'aigit-agent')):
        return proc_dict(
            False, None, f'{strace_err}; shims cannot observe entry outside bin_dir ({cmd_cnt[0]})',
            entry_is_agent=entry_is_agent,
        )
    log_path = os.path.join(home, f'procs-{kind}.log')
    if os.path.exists(log_path):
        os.remove(log_path)
    extra = {'HOOKBENCH_PROC_LOG': log_path}
    if host in BUNDLED_ADAPTERS and bins:
        extra['AIGIT_AGENT_BIN'] = os.path.join(bins, exe_name('aigit-agent'))
    cenv = make_env(count_bins, home, sysbin=sysbin, tmp_dir=tmp_dir, extra=extra, git_mode=git_mode)
    res = run(cmd_cnt, w, cenv, payload, check=False)
    verify_fn(host, kind, res, allow_context=allow_ctx)
    counts = {'aigit_agent': 0, 'aigit': 0, 'git': 0}
    for name in read_nonempty_lines(log_path):
        key = 'aigit_agent' if name == 'aigit-agent' else (name if name in counts else None)
        if key:
            counts[key] += 1
    if entry_is_agent and counts['aigit_agent'] == 0:
        return proc_dict(
            False, None, f'{strace_err}; counting shim did not observe aigit-agent entry',
            entry_is_agent=entry_is_agent,
        )
    extra_base = max(0, counts['aigit_agent'] - 1) if entry_is_agent else counts['aigit_agent']
    total = (0 if entry_is_agent else 1) + counts['aigit_agent'] + counts['aigit'] + counts['git']
    return proc_dict(
        True, 'shims', None, counts['aigit_agent'], extra_base, counts['aigit'], counts['git'], total,
        entry_is_agent,
    )


def assert_short_circuit_procs(host, kind, procs):
    if not procs.get('available'):
        return
    expected_agent_entries = 1 if procs.get('entry_is_agent') else 0
    if procs['extra_base'] != 0 or procs['aigit_agent'] != expected_agent_entries:
        raise BenchFailure(f'{host}/{kind}: extra_base={procs["extra_base"]} aigit_agent={procs["aigit_agent"]}, expected short-circuit')
    if procs['aigit'] != 0 or procs['git'] != 0:
        raise BenchFailure(f'{host}/{kind}: unexpected aigit={procs["aigit"]} git={procs["git"]}')
    if procs.get('method') == 'strace' and procs.get('total') != 1:
        raise BenchFailure(f'{host}/{kind}: expected total=1 on short-circuit, got total={procs["total"]}')


def assert_non_short_circuit_procs(host, kind, procs):
    if not procs.get('available'):
        return
    if procs.get('entry_is_agent') and procs['aigit_agent'] < 1:
        raise BenchFailure(f'{host}/{kind}: expected aigit-agent entry, got aigit_agent={procs["aigit_agent"]}')
    if (
        not procs.get('entry_is_agent')
        and host not in BUNDLED_ADAPTERS
        and (procs['aigit_agent'] < 1 or procs['extra_base'] < 1)
    ):
        raise BenchFailure(f'{host}/{kind}: expected >=1 aigit-agent launch, got aigit_agent={procs["aigit_agent"]} extra_base={procs["extra_base"]}')
    if kind in AIGIT_REQUIRED_METRICS and procs['aigit'] < 1:
        raise BenchFailure(f'{host}/{kind}: expected >=1 aigit launch, got aigit={procs["aigit"]}')


def diff_procs(cur_p, base_p):
    if not (cur_p.get('available') and base_p.get('available')):
        reason = '; '.join(r for r in (cur_p.get('reason'), base_p.get('reason')) if r) or 'process counts unavailable'
        return {
            'available': False, 'reason': reason,
            'aigit_agent_diff': None, 'extra_base_diff': None, 'aigit_diff': None, 'git_diff': None, 'total_diff': None,
        }
    out = {
        'available': True, 'reason': None,
        **{f'{k}_diff': cur_p[k] - base_p[k] for k in ('aigit_agent', 'extra_base', 'aigit', 'git', 'total')},
    }
    if cur_p.get('consistent_across_rounds') is False or base_p.get('consistent_across_rounds') is False:
        out['consistent_across_rounds'] = False
    return out


def _safe_cmd_line(args, cwd=None):
    try:
        r = subprocess.run(args, cwd=cwd, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=10)
        return r.stdout.strip().splitlines()[0] if r.returncode == 0 and r.stdout.strip() else None
    except (OSError, subprocess.SubprocessError):
        return None


def collect_environment(bin_dir, cmp_bin_dir=None):
    loadavg = None
    if hasattr(os, 'getloadavg'):
        try:
            loadavg = [round(x, 2) for x in os.getloadavg()]
        except OSError:
            loadavg = None
    repo_dir = os.path.dirname(os.path.abspath(__file__))
    env_info = {
        'timestamp_utc': datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
        'platform': py_platform.platform(),
        'machine': py_platform.machine(),
        'cpu_count': os.cpu_count(),
        'loadavg': loadavg,
        'python_version': py_platform.python_version(),
        'git_version': _safe_cmd_line(['git', '--version']),
        'git_head': _safe_cmd_line(['git', 'rev-parse', '--short', 'HEAD'], cwd=repo_dir),
        'aigit_version': _safe_cmd_line([os.path.join(bin_dir, exe_name('aigit')), '--version']),
        'aigit_agent_version': _safe_cmd_line([os.path.join(bin_dir, exe_name('aigit-agent')), '--version']),
    }
    if cmp_bin_dir and os.path.abspath(cmp_bin_dir) != os.path.abspath(bin_dir):
        env_info['compare_aigit_version'] = _safe_cmd_line([os.path.join(cmp_bin_dir, exe_name('aigit')), '--version'])
        env_info['compare_aigit_agent_version'] = _safe_cmd_line([os.path.join(cmp_bin_dir, exe_name('aigit-agent')), '--version'])
    return env_info
