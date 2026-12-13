#!/usr/bin/env python3
"""Replay Codex `exec_command` -> `write_stdin` background sessions fully offline.

Runs the local `codex` CLI against a loopback fake model with fixed
Responses-API SSE scripts, records the real hook payloads with a throwaway
recorder and prints them as sanitized JSONL. One-turn scenarios use
`codex exec`; multi-turn ones keep one `codex app-server` (the engine behind
the TUI and desktop app) alive across turns.

Isolation (refuses to run when any part is missing):
- re-execs itself inside `unshare -rn` (an empty network namespace with only
  loopback up) and checks that loopback is the only interface, so nothing
  can reach a real model, account or remote;
- fresh temporary HOME, CODEX_HOME and git repos in a from-scratch
  environment: no real config, credential or session is read;
- the only hooks are the recorder entries written here into the temporary
  CODEX_HOME: `codex exec` runs them with `--dangerously-bypass-hook-trust`,
  the app server only after `hooks/list` shows nothing but those entries,
  whose hashes are then trusted in the temporary config;
- the scripted commands are `echo`/`printf`/`sleep` in the temporary repo.

The script is static except for one value copied from the request: the
session id Codex printed in an earlier tool output (`{sid:<call_id>}`), so
`write_stdin` can address it; if missing, a fixed unknown id is sent and noted.

usage (Linux only; raw records stay local, in `--raw-dir` if given):
  codex_bg_probe.py [--codex PATH] [--scenario NAME ...] [--out FILE]
                    [--raw-dir DIR] [--timeout SECS]
  codex_bg_probe.py record <log.jsonl>          (hook recorder, internal)
"""
import argparse
import http.server
import json
import os
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

NETNS_FLAG = '--inside-netns'
UNKNOWN_SID = 424242
HOOK_EVENTS = ('SessionStart', 'UserPromptSubmit', 'PreToolUse', 'PostToolUse',
               'Stop', 'SubagentStop', 'Interrupt', 'SessionEnd')


def call(call_id, name, **args):
    return {'call_id': call_id, 'name': name, 'args': args}


def exec_cmd(call_id, cmd, yield_ms):
    return call(call_id, 'exec_command', cmd=cmd, yield_time_ms=yield_ms)


def poll(call_id, of, yield_ms):
    return call(call_id, 'write_stdin', session_id='{sid:%s}' % of, chars='',
                yield_time_ms=yield_ms)


# name -> (driver, turns[, app options]). A turn is a list of model
# responses, each a list of tool calls; after its last response the model
# sends a final message.
SCENARIOS = {
    # One task, three tool ids: launch (still running), poll (still
    # running), poll (exits 0).
    'same_task': ('exec', [[
        [exec_cmd('call_a1', 'printf start; sleep 9; printf end', 500)],
        [poll('call_a2', 'call_a1', 500)],
        [poll('call_a3', 'call_a1', 30000)],
    ]]),
    # Two independent tasks launched in one response, then each polled to
    # its end: the first exits 0, the second exits non-zero.
    'parallel': ('exec', [[
        [exec_cmd('call_b1', 'sleep 3; printf one', 500),
         exec_cmd('call_b2', 'sleep 3; printf two; sleep bad', 500)],
        [poll('call_b3', 'call_b1', 30000)],
        [poll('call_b4', 'call_b2', 30000)],
    ]]),
    # A task left running when the turn ends; never polled.
    'unfinished': ('exec', [[
        [exec_cmd('call_c1', 'sleep 20; printf late', 500)],
    ]]),
    # A task that exits while another foreground call runs, polled only
    # afterwards: shows whether its end is reported at exit or at the poll.
    'exit_unpolled': ('exec', [[
        [exec_cmd('call_e1', 'sleep 2; printf early', 500)],
        [exec_cmd('call_e2', 'sleep 6; printf fg', 30000)],
        [poll('call_e3', 'call_e1', 500)],
    ]]),
    # Controls: foreground success, foreground failure, poll of an id that
    # was never handed out.
    'controls': ('exec', [[
        [exec_cmd('call_d1', 'echo hi', 10000)],
        [exec_cmd('call_d2', 'echo no; sleep bad', 10000)],
        [call('call_d3', 'write_stdin', session_id=UNKNOWN_SID, chars='',
              yield_time_ms=500)],
    ]]),
    # Launched in turn 1, which ends with it running; in turn 2 of the same
    # live app-server thread an independent task starts, the old one is
    # polled to its end while the new one still runs, then the new one ends.
    'cross_turn': ('app', [
        [[exec_cmd('call_f1', 'sleep 6; printf crossed', 500)]],
        [[exec_cmd('call_f2', 'sleep 12; printf other', 500)],
         [poll('call_f3', 'call_f1', 30000)],
         [poll('call_f4', 'call_f2', 30000)]],
    ]),
    # A command the user declines at the approval prompt: whether a
    # PreToolUse is left without its PostToolUse.
    'declined': ('app', [
        [[exec_cmd('call_g1', 'sleep 1; printf declined', 10000)]],
    ], {'approval': 'untrusted', 'decision': 'decline'}),
}


# ---------------------------------------------------------------- recorder

def read_hooks(log_path):
    if not os.path.exists(log_path):
        return []
    with open(log_path, encoding='utf-8') as f:
        return [json.loads(line) for line in f if line.strip()]


def record(log_path):
    data = sys.stdin.read()
    try:
        payload = json.loads(data)
    except ValueError:
        payload = {'unparsed': data}
    with open(log_path, 'a', encoding='utf-8') as f:
        f.write(json.dumps({'env_scenario': os.environ.get('PROBE_SCENARIO'),
                            't': time.time(), 'payload': payload}) + '\n')
    return 0


# ------------------------------------------------------------- fake model

SID_RE = re.compile(r'session ID (\d+)')


def output_text(item):
    out = item.get('output')
    if isinstance(out, str):
        return out
    if isinstance(out, list):
        return ''.join(str(p.get('text', '')) for p in out if isinstance(p, dict))
    return ''


def is_prompt(item):
    """A user message carrying one of this script's turn prompts."""
    if item.get('type') != 'message' or item.get('role') != 'user':
        return False
    parts = item.get('content') or []
    return any(isinstance(p, dict) and str(p.get('text', '')).startswith('probe ')
               for p in parts)


def resolve_args(args, outputs, notes):
    def fill(value):
        if isinstance(value, str) and value.startswith('{sid:'):
            of = value[5:-1]
            m = SID_RE.search(outputs.get(of, ''))
            if m:
                return int(m.group(1))
            notes.append('no session id in output of %s; sent %d' % (of, UNKNOWN_SID))
            return UNKNOWN_SID
        return value
    return {k: fill(v) for k, v in args.items()}


def sse(events):
    return ''.join('event: %s\ndata: %s\n\n' % (e['type'], json.dumps(e)) for e in events)


def model_reply(turns, body, notes, emitted):
    """The SSE text for the next scripted step: the turn is the number of
    prompts so far, the step the number of function calls since the last."""
    items = [i for i in body.get('input') or [] if isinstance(i, dict)]
    prompts = [n for n, i in enumerate(items) if is_prompt(i)]
    since = items[prompts[-1]:] if prompts else items
    calls = sum(1 for i in since if i.get('type') == 'function_call')
    outputs = {i.get('call_id'): output_text(i) for i in items
               if i.get('type') == 'function_call_output'}
    steps = turns[len(prompts) - 1] if 0 < len(prompts) <= len(turns) else []
    starts = [sum(len(s) for s in steps[:n]) for n in range(len(steps))]
    step = steps[starts.index(calls)] if calls in starts else None
    rid = 'resp_%d_%d' % (len(prompts), calls)
    events = [{'type': 'response.created', 'response': {'id': rid}}]
    if step is None:
        events.append({'type': 'response.output_item.done', 'item': {
            'type': 'message', 'role': 'assistant', 'id': 'msg_' + rid,
            'content': [{'type': 'output_text', 'text': 'probe done'}]}})
        emitted.append('final message')
    for c in step or []:
        args = resolve_args(c['args'], outputs, notes)
        emitted.append('%s %s %s' % (c['call_id'], c['name'], json.dumps(args)))
        events.append({'type': 'response.output_item.done', 'item': {
            'type': 'function_call', 'call_id': c['call_id'], 'name': c['name'],
            'arguments': json.dumps(args)}})
    events.append({'type': 'response.completed', 'response': {'id': rid, 'usage': {
        'input_tokens': 0, 'input_tokens_details': None, 'output_tokens': 0,
        'output_tokens_details': None, 'total_tokens': 0}}})
    return sse(events)


class FakeModel(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__(('127.0.0.1', 0), Handler)
        self.scenario, self.log, self.tools = None, [], set()


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def entry(self, method):
        entry = {'scenario': self.server.scenario, 't': time.time(), 'method': method,
                 'path': self.path.split('?')[0]}
        self.server.log.append(entry)
        return entry

    def do_GET(self):
        self.entry('GET')
        self.send_error(404)

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))
        entry = self.entry('POST')
        try:
            body = json.loads(raw)
        except ValueError:
            body = None
        if not entry['path'].endswith('/responses') or not isinstance(body, dict):
            self.send_error(404)
            return
        for t in body.get('tools') or []:
            if isinstance(t, dict) and t.get('name'):
                self.server.tools.add(t['name'])
        entry['reply'], entry['notes'] = [], []
        turns = SCENARIOS[self.server.scenario][1]
        data = model_reply(turns, body, entry['notes'], entry['reply']).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)


# ---------------------------------------------------------- codex drivers

EXEC_LINE = re.compile(r'^ *(succeeded|exited -?\d+|failed|ERROR).*$', re.M)


class Ctx:
    """One temporary world shared by all scenarios of a run."""

    def __init__(self, root, codex, server, timeout):
        self.root, self.codex, self.server, self.timeout = root, codex, server, timeout
        self.home = os.path.join(root, 'home')
        self.codex_home = os.path.join(root, 'codex-home')
        self.log = os.path.join(root, 'hooks.jsonl')
        self.recorder = '%s -I %s record %s' % (sys.executable, os.path.abspath(__file__),
                                                self.log)
        self.trusted = False
        for d in (self.home, self.codex_home, os.path.join(root, 'tmp')):
            os.makedirs(d)
        dirs = [os.path.dirname(os.path.realpath(codex)), os.path.dirname(codex),
                '/usr/local/bin', '/usr/bin', '/bin']
        self.env = {
            'PATH': os.pathsep.join(dirs), 'HOME': self.home, 'LANG': 'C.UTF-8',
            'CODEX_HOME': self.codex_home, 'TMPDIR': os.path.join(root, 'tmp'),
            'XDG_CONFIG_HOME': os.path.join(self.home, '.config'),
            'GIT_CONFIG_GLOBAL': os.path.join(self.home, '.gitconfig'),
            'GIT_CONFIG_NOSYSTEM': '1', 'GIT_AUTHOR_NAME': 'probe',
            'GIT_AUTHOR_EMAIL': 'probe@invalid', 'GIT_COMMITTER_NAME': 'probe',
            'GIT_COMMITTER_EMAIL': 'probe@invalid',
        }
        self.write_config([])
        hook = {'type': 'command', 'command': self.recorder}
        with open(os.path.join(self.codex_home, 'hooks.json'), 'w') as f:
            json.dump({'hooks': {e: [{'hooks': [hook]}] for e in HOOK_EVENTS}}, f, indent=2)

    def write_config(self, trust):
        lines = [
            'model = "probe-model"', 'model_provider = "probe"',
            'approval_policy = "never"', 'sandbox_mode = "workspace-write"',
            '[model_providers.probe]', 'name = "probe"',
            'base_url = "http://127.0.0.1:%d/v1"' % self.server.server_address[1],
            'wire_api = "responses"', 'requires_openai_auth = false',
            'supports_websockets = false', 'request_max_retries = 0',
            'stream_max_retries = 0',
        ]
        for key, digest in trust:
            lines += ['[hooks.state.%s]' % json.dumps(key),
                      'trusted_hash = %s' % json.dumps(digest)]
        with open(os.path.join(self.codex_home, 'config.toml'), 'w') as f:
            f.write('\n'.join(lines) + '\n')

    def repo(self, name):
        path = os.path.join(self.root, 'repo-' + name)
        os.makedirs(path)
        for args in (['init', '-q'], ['commit', '-q', '--allow-empty', '-m', 'init']):
            subprocess.run(['git', *args], cwd=path, env=self.env, check=True)
        return path


def run_exec(ctx, name, turns, repo):
    if len(turns) != 1:
        sys.exit('scenario %s: `codex exec` runs exactly one turn' % name)
    args = [ctx.codex, 'exec', '--skip-git-repo-check', '--dangerously-bypass-hook-trust',
            '-C', repo, 'probe %s turn 1' % name]
    proc = subprocess.run(args, cwd=repo, env=dict(ctx.env, PROBE_SCENARIO=name),
                          stdin=subprocess.DEVNULL, capture_output=True, text=True,
                          timeout=ctx.timeout)
    lines = [m.group(0).strip() for m in EXEC_LINE.finditer(proc.stderr)]
    return {'exit': proc.returncode, 'exec_status': lines, 'stderr': proc.stderr}


class AppServer:
    """`codex app-server` over stdio JSON-RPC, used from a single thread."""

    def __init__(self, ctx, name, repo, decision=None):
        self.ctx, self.next_id, self.inbox = ctx, 0, queue.Queue()
        self.notes, self.decision = [], decision
        self.proc = subprocess.Popen(
            [ctx.codex, 'app-server'], cwd=repo, env=dict(ctx.env, PROBE_SCENARIO=name),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
            text=True)
        threading.Thread(target=self.pump, daemon=True).start()
        self.request('initialize', {'clientInfo': {'name': 'probe', 'version': '0'}})
        self.send({'method': 'initialized'})

    def pump(self):
        for line in self.proc.stdout:
            if line.strip():
                self.inbox.put(json.loads(line))
        self.inbox.put(None)

    def send(self, msg):
        self.proc.stdin.write(json.dumps(msg) + '\n')
        self.proc.stdin.flush()

    def wait(self, match):
        deadline = time.time() + self.ctx.timeout
        while time.time() < deadline:
            try:
                msg = self.inbox.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                continue
            if msg is None:
                sys.exit('app-server exited early')
            if 'method' in msg and 'id' in msg:
                self.answer(msg)
                continue
            if 'method' in msg:
                self.notes.append(msg['method'])
            if match(msg):
                return msg
        sys.exit('timed out waiting for app-server')

    def answer(self, msg):
        """Answer a command approval with the scenario's preset decision."""
        if msg['method'] != 'item/commandExecution/requestApproval' or not self.decision:
            sys.exit('unexpected server request %s' % msg['method'])
        self.notes.append('answered %s: %s' % (msg['method'], self.decision))
        self.send({'id': msg['id'], 'result': {'decision': self.decision}})

    def request(self, method, params):
        self.next_id += 1
        rid = self.next_id
        self.send({'id': rid, 'method': method, 'params': params})
        msg = self.wait(lambda m: m.get('id') == rid and 'method' not in m)
        if 'error' in msg:
            sys.exit('%s failed: %s' % (method, msg['error']))
        return msg['result']

    def close(self):
        self.proc.stdin.close()
        try:
            return self.proc.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            return self.proc.wait()


def trust_own_hooks(ctx, name, repo):
    """Trust exactly the recorder entries; refuse if any other hook exists."""
    app = AppServer(ctx, name, repo)
    listed = app.request('hooks/list', {'cwds': [repo]})['data']
    app.close()
    hooks = [h for entry in listed for h in entry['hooks']]
    foreign = [h.get('key') for h in hooks if h.get('command') != ctx.recorder]
    if foreign or len(hooks) != len(HOOK_EVENTS):
        sys.exit('refusing to trust hooks: unexpected entries %s' % foreign)
    ctx.write_config([(h['key'], h['currentHash']) for h in hooks])
    ctx.trusted = True


def run_app(ctx, name, turns, repo, approval='never', decision=None):
    if not ctx.trusted:
        trust_own_hooks(ctx, name, repo)
    app = AppServer(ctx, name, repo, decision)
    thread = app.request('thread/start', {'cwd': repo, 'approvalPolicy': approval,
                                          'sandbox': 'workspace-write'})['thread']['id']
    for n in range(len(turns)):
        app.request('turn/start', {'threadId': thread, 'input': [
            {'type': 'text', 'text': 'probe %s turn %d' % (name, n + 1)}]})
        app.wait(lambda m: m.get('method') == 'turn/completed')
    code = app.close()
    seen = sorted(set(app.notes))
    return {'exit': code, 'exec_status': [], 'notifications': seen}


def run_scenario(ctx, name):
    driver, turns, *options = SCENARIOS[name]
    repo = ctx.repo(name)
    ctx.server.scenario = name
    start = time.time()
    run = run_exec if driver == 'exec' else run_app
    result = run(ctx, name, turns, repo, **(options[0] if options else {}))
    return {'scenario': name, 'driver': driver, 't': start, **result}


def assert_offline():
    """Refuse to run unless the only network interface is loopback.

    `/proc/self/net/dev` follows the current network namespace;
    `/sys/class/net` would still show the host's sysfs."""
    with open('/proc/self/net/dev') as f:
        names = sorted(line.split(':')[0].strip() for line in f if ':' in line)
    if names != ['lo']:
        sys.exit('refusing to run: network interfaces besides loopback: %s' % names)


def keep_raw(raw_dir, report, root):
    os.makedirs(raw_dir, exist_ok=True)
    with open(os.path.join(raw_dir, 'raw.json'), 'w') as f:
        json.dump(report, f, indent=1)
    sessions = os.path.join(root, 'codex-home', 'sessions')
    if os.path.isdir(sessions):
        shutil.copytree(sessions, os.path.join(raw_dir, 'sessions'), dirs_exist_ok=True)


def inside(opts):
    assert_offline()
    codex = shutil.which(opts.codex) or opts.codex
    if not os.path.exists(codex):
        sys.exit('codex not found: %s' % opts.codex)
    root = tempfile.mkdtemp(prefix='codex-bg-probe-')
    server = FakeModel()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        ctx = Ctx(root, codex, server, opts.timeout)
        runs = [run_scenario(ctx, n) for n in opts.scenario]
        report = {'runs': runs, 'requests': server.log,
                  'tools_offered': sorted(server.tools), 'hooks': read_hooks(ctx.log)}
        if opts.raw_dir:
            keep_raw(opts.raw_dir, report, root)
        text = ''.join(json.dumps(line, ensure_ascii=False) + '\n'
                       for line in sanitize(report, root))
    finally:
        server.shutdown()
        shutil.rmtree(root, ignore_errors=True)
    if not opts.out:
        sys.stdout.write(text)
        return 0
    with open(opts.out, 'w', encoding='utf-8') as f:
        f.write(text)
    return 0


# -------------------------------------------------------------- sanitize

DROP_KEYS = ('model', 'permission_mode', 't', 'stderr')


class Names:
    """Replace run-specific values with stable placeholders."""

    def __init__(self, root):
        self.root, self.maps = root, {}

    def tag(self, kind, value):
        if kind == 'PROC' and value == str(UNKNOWN_SID):
            return value
        m = self.maps.setdefault(kind, {})
        if value not in m:
            m[value] = '<%s-%d>' % (kind, len(m) + 1)
        return m[value]

    def text(self, s):
        s = s.replace(os.path.realpath(self.root), '<TMP>').replace(self.root, '<TMP>')
        s = SID_RE.sub(lambda m: 'session ID ' + self.tag('PROC', m.group(1)), s)
        s = re.sub(r'"session_id": (\d+)', lambda m: '"session_id": "%s"'
                   % self.tag('PROC', m.group(1)), s)
        s = re.sub(r'Chunk ID: \S+', 'Chunk ID: <CHUNK>', s)
        s = re.sub(r'Wall time: [0-9.]+ seconds', 'Wall time: <T> seconds', s)
        return re.sub(r' in \d+ms', ' in <T>ms', s)

    def value(self, key, v):
        tags = {'session_id': 'SESSION', 'turn_id': 'TURN', 'agent_id': 'AGENT'}
        if key in tags and isinstance(v, str):
            return self.tag(tags[key], v)
        if key in ('session_id', 'process_id') and isinstance(v, int):
            return self.tag('PROC', str(v))
        if key == 'transcript_path':
            return '<TRANSCRIPT>'
        if isinstance(v, str):
            return self.text(v)
        if isinstance(v, dict):
            return {k: self.value(k, x) for k, x in v.items() if k not in DROP_KEYS}
        if isinstance(v, list):
            return [self.value(key, x) for x in v]
        return v


def timeline(report):
    """Model requests and hook calls per scenario, in wall-clock order."""
    starts = {r['scenario']: r['t'] for r in report['runs']}
    rows = [(r['t'], 'model_request', r['scenario'], r) for r in report['requests']]
    rows += [(h['t'], 'hook', h.get('env_scenario'), h['payload']) for h in report['hooks']]
    rows.sort(key=lambda row: row[0])
    for t, kind, scenario, body in rows:
        yield kind, scenario, int(t - starts.get(scenario, t)), body


def summarize(report):
    """Per scenario: which call ids got Pre/PostToolUse, and the fields seen."""
    out = {}
    for kind, scenario, _, body in timeline(report):
        s = out.setdefault(scenario, {'calls': {}, 'fields': {}})
        if kind == 'model_request':
            for r in body.get('reply', []):
                if r != 'final message':
                    cid, tool = r.split(' ')[:2]
                    s['calls'][cid] = {'tool': tool, 'pre': 0, 'post': 0}
            continue
        event = body.get('hook_event_name')
        s['fields'].setdefault(event, set()).update(body)
        cid = body.get('tool_use_id')
        if event in ('PreToolUse', 'PostToolUse') and cid in s['calls']:
            s['calls'][cid]['pre' if event == 'PreToolUse' else 'post'] += 1
    for name, s in out.items():
        fields = {e: sorted(set(f) - set(DROP_KEYS)) for e, f in s['fields'].items()}
        yield {'kind': 'summary', 'scenario': name, 'calls': s['calls'], 'fields': fields}


def sanitize(report, root):
    names = Names(root)
    out = [{'kind': 'run', **names.value('', r)} for r in report['runs']]
    out.append({'kind': 'tools_offered', 'names': report['tools_offered']})
    out.extend(summarize(report))
    for kind, scenario, at, body in timeline(report):
        row = {'kind': kind, 'scenario': scenario, 'at_s': at}
        out.append({**row, **names.value('', {k: v for k, v in body.items()
                                               if k != 'scenario'})})
    return out


# ------------------------------------------------------------------ main

def reexec_in_netns(argv):
    if not shutil.which('unshare') or not shutil.which('ip'):
        sys.exit('refusing to run: need `unshare` and `ip` for an offline network namespace')
    script = 'ip link set lo up && exec "$@"'
    cmd = ['unshare', '-rn', 'sh', '-c', script, 'sh', sys.executable, '-I',
           os.path.abspath(__file__), NETNS_FLAG, *argv]
    return subprocess.run(cmd).returncode


def parse(argv):
    ap = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    ap.add_argument('--codex', default='codex')
    ap.add_argument('--scenario', action='append', choices=sorted(SCENARIOS))
    ap.add_argument('--out')
    ap.add_argument('--raw-dir', help='also keep the unsanitized report (local only)')
    ap.add_argument('--timeout', type=int, default=180)
    opts = ap.parse_args(argv)
    opts.scenario = opts.scenario or list(SCENARIOS)
    return opts


def main(argv):
    if argv[:1] == ['record']:
        return record(argv[1])
    if argv[:1] == [NETNS_FLAG]:
        return inside(parse(argv[1:]))
    parse(argv)
    return reexec_in_netns(argv)


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
