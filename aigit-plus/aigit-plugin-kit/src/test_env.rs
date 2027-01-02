//! 启动测试命令时隔离调用者的仓库和会话。

use std::process::Command;

/// 被测命令和临时仓库都从自己的现场出发。工具链、宿主配置目录和
/// AIGIT_TEST_* 保留。需要特定作者或 hook 的用例在这之后显式传入。
pub fn isolate_test_env(cmd: &mut Command) {
    crate::aigit::clear_detached_env(cmd);
    for name in [
        "AIGIT_EXE",
        "AIGIT_AGENT",
        "AIGIT_CARD_ID",
        "AIGIT_CARD_EXECUTION",
        "CODEX_THREAD_ID",
        "CLAUDE_CODE_SESSION_ID",
        "ANTIGRAVITY_ROOT_CONVERSATION_ID",
        "ANTIGRAVITY_CONVERSATION_ID",
        "DSH_SESSION_ID",
        "AIGIT_AGENT_LOG",
        "AIGIT_AGENT_REPLY",
        "CLAUDE_CODE_MESSAGING_SOCKET",
        "CLAUDE_CODE_MESSAGING_TOKEN",
        "ANTIGRAVITY_SERVER_CSRF_TOKEN",
        "AIGIT_AGY_WAKE",
        "GIT_NAMESPACE",
        "GIT_SHALLOW_FILE",
        "GIT_GRAFT_FILE",
        "GIT_QUARANTINE_PATH",
        "GIT_REPLACE_REF_BASE",
        "GIT_SUPER_PREFIX",
    ] {
        cmd.env_remove(name);
    }
    // `aigit setup` installs the background service. A test must never reach the
    // one of the machine it runs on.
    cmd.env("AIGIT_NO_SERVICE", "1");
    // The host can inject Git configuration through a counted environment
    // block.  Test repositories must not inherit those entries because they
    // bypass the isolated global config above.
    for (name, _) in std::env::vars_os() {
        let Some(name_text) = name.to_str() else {
            continue;
        };
        if matches!(
            name_text,
            "GIT_CONFIG"
                | "GIT_CONFIG_PARAMETERS"
                | "GIT_CONFIG_SYSTEM"
                | "GIT_CONFIG_GLOBAL"
                | "GIT_CONFIG_LOCAL"
                | "GIT_CONFIG_COUNT"
        ) || name_text.starts_with("GIT_CONFIG_KEY_")
            || name_text.starts_with("GIT_CONFIG_VALUE_")
        {
            cmd.env_remove(name);
        }
    }
}
