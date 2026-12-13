"""Shared constants for the standalone `claude-code` external host adapter."""

PROTOCOL_VERSION = 1
HOST_ID = "claude-code"
PROGRAM_NAME = "aigit-agent-claude-code"
SCOPES = ["project"]
WAKE_CAPS = {"can_wake": False, "checks_idle": False}
MAX_FRAME = 4 * 1024 * 1024
DIAG_BYTES = 4096

HOOK_MOMENTS = {
    "SessionStart": "session_start",
    "SessionEnd": "session_end",
    "UserPromptSubmit": "turn_start",
    "PreToolUse": "before_tool",
    "PostToolUse": "after_tool",
    "PostToolUseFailure": "after_tool",
    "Stop": "turn_end",
    "StopFailure": "turn_end",
    "SubagentStop": "turn_end",
}
SUPPORTED_HOOKS = tuple(HOOK_MOMENTS.keys())
