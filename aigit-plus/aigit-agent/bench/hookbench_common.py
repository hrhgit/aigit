"""Shared host and metric definitions for hookbench."""

from hookbench_procs import EXTERNAL_HOSTS

from hookbench_subagent import SUBAGENT_METRICS

ALL_HOSTS = EXTERNAL_HOSTS
BASE_METRICS = ('pre_tool', 'post_edit', 'post_read')
DEFAULT_ENTRY = '{bin_dir}/aigit-agent hook {host} {event}'
TIMING_SCOPE = 'end_to_end_hook_wall_ms_excluding_verify_and_model_wait'
SIMULATION_NOTE = (
    'Offline synthetic hook JSON payloads in isolated temporary repositories; '
    'measures hook/adapter/base/CLI overhead only, NOT a real host client process.'
)
HOST_SPECS = {
    'claude':      {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'claude-code': {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'codex':       {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'agy':         {'session_start': 'SessionStart', 'pre_tool': 'PreToolUse', 'post_edit': 'PostToolUse', 'post_read': 'PostToolUse'},
    'dsh':         {'session_start': 'agent/created', 'pre_tool': 'tools/pre-execute', 'post_edit': 'tools/post-execute', 'post_read': 'tools/post-execute'},
    'demo':        {'session_start': 'session_start', 'pre_tool': 'before_tool', 'post_edit': 'after_tool', 'post_read': 'after_tool'},
}
