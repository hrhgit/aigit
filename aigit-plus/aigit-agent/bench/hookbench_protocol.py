"""Host payload construction and reply validation."""

import os
import shlex

from hookbench_common import DEFAULT_ENTRY, HOST_SPECS
from hookbench_procs import (
    BenchFailure, BenchUsageError, EXTERNAL_HOSTS, exe_name, parse_json_obj,
)


def build_payload(host, kind, w, file_path, transcript_path='/dev/null'):
    event = HOST_SPECS[host][kind]
    if host in ('claude', 'claude-code', 'codex'):
        p = {'session_id': 's1', 'transcript_path': transcript_path, 'cwd': w, 'hook_event_name': event}
        if kind == 'session_start':
            p['source'] = 'startup'
        elif kind == 'pre_tool':
            p.update(tool_name='Edit', tool_input={'file_path': file_path})
        elif kind == 'post_edit':
            p.update(tool_name='Edit', tool_input={'file_path': file_path}, tool_response={'success': True})
        elif kind == 'post_read':
            tool = 'Read' if host in ('claude', 'claude-code') else 'read_file'
            p.update(tool_name=tool, tool_input={'file_path': file_path}, tool_response={'success': True})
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
        p = {'session_id': 's1', 'cwd': w, 'hook': event, 'dsh_event': event}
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


def entry_cmd(template, bin_dir, host, event, cwd, program=None):
    if host in EXTERNAL_HOSTS and template is None:
        return [program, 'hook', event]
    if template is None or template == DEFAULT_ENTRY:
        return [os.path.join(bin_dir, exe_name('aigit-agent')), 'hook', host, event]
    tokens = shlex.split(template)
    if not tokens:
        raise BenchUsageError('entry command template must not be empty')
    fields = {'bin_dir': bin_dir, 'host': host, 'event': event, 'cwd': cwd, 'program': program or ''}
    return [tok.format(**fields) for tok in tokens]


def is_agent_entry(cmd):
    return os.path.basename(cmd[0]).lower() in ('aigit-agent', 'aigit-agent.exe')


def assert_context_reply(host, obj, expected_event, ctx):
    if host in ('claude', 'claude-code', 'codex'):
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
