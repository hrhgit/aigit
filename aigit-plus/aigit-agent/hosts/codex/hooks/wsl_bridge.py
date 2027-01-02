"""Forward Windows Codex hook JSON to the aigit adapter inside WSL."""

import json
import os
from pathlib import Path, PureWindowsPath
import re
import subprocess
import sys


def wsl_path(value, distro, *, allow_drive=False):
    if not isinstance(value, str):
        return None
    if value.startswith("/") and not value.startswith("//"):
        return value
    value = value.replace("/", "\\")
    if value.casefold().startswith("\\\\?\\unc\\"):
        value = "\\\\" + value[8:]
    elif value.startswith("\\\\?\\"):
        value = value[4:]
    path = PureWindowsPath(value)
    if not path.is_absolute():
        return None
    if path.drive.casefold() in (
        rf"\\wsl.localhost\{distro}".casefold(),
        rf"\\wsl$\{distro}".casefold(),
    ):
        return "/" + "/".join(path.parts[1:])
    if allow_drive and re.fullmatch(r"[a-zA-Z]:", path.drive):
        result = subprocess.run(
            ["wslpath", "-u", str(path)], capture_output=True, text=True,
        )
        if result.returncode == 0:
            return result.stdout.rstrip("\r\n")
    return None


def normalize_paths(payload, names, distro):
    for name in names:
        path = wsl_path(payload.get(name), distro, allow_drive=True)
        if path is not None:
            payload[name] = path


def normalize_patch_paths(patch, distro):
    if not isinstance(patch, str):
        return patch
    return re.sub(
        r"(?m)^(\*\*\* (?:Add File|Update File|Delete File|Move to): )([^\r\n]+)",
        lambda entry: entry[1] + (wsl_path(entry[2], distro, allow_drive=True) or entry[2]),
        patch,
    )


def main():
    distro = os.environ["WSL_DISTRO_NAME"]
    payload = json.load(sys.stdin.buffer)
    cwd = wsl_path(payload.get("cwd"), distro)
    if cwd is None:
        return 0
    payload["cwd"] = cwd
    payload["hook_event_name"] = sys.argv[1]
    normalize_paths(payload, ("transcript_path", "agent_transcript_path"), distro)
    tool_input = payload.get("tool_input")
    is_patch = payload.get("tool_name") == "apply_patch"
    if isinstance(tool_input, dict):
        normalize_paths(
            tool_input,
            ("cwd", "workdir", "path", "file_path", "notebook_path", "directory"),
            distro,
        )
        if is_patch:
            for key in ("input", "patch", "command"):
                if key in tool_input:
                    tool_input[key] = normalize_patch_paths(tool_input[key], distro)
    elif is_patch:
        payload["tool_input"] = normalize_patch_paths(tool_input, distro)
    # The source and release package share this relative layout. Use the
    # release's sibling adapter when installed and the user's current one
    # when invoking the bridge directly from a source checkout.
    adapter = Path(__file__).absolute().parents[3] / "bin/aigit-agent-hook"
    if not adapter.is_file():
        adapter = Path.home() / ".local/aigit/bin/aigit-agent-hook"
    process = subprocess.run(
        [adapter, "codex"],
        input=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
    )
    return process.returncode


if __name__ == "__main__":
    sys.exit(main())
