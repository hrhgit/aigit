package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit/kittest"
)

// 设成旧版 aigit-logs 的路径时，第二台机器用旧版，核对新旧两版能互查。
const oldVersion = "AIGIT_TEST_OLD_LOGS"

func machine(t *testing.T, name, remote string) *kittest.Repo {
	t.Helper()
	r := repo(t)
	r.Install("aigit-multi", kittest.Program(t, "aigit-multi", ""))
	r.Install("aigit-versions", kittest.Program(t, "aigit-versions", "aigit-pro/aigit-versions"))
	r.Git("remote", "add", "origin", remote)
	r.Git("fetch", "-q", "origin")
	r.Git("reset", "-q", "--hard", "origin/main")
	r.Git("config", "aigit.machineName", name)
	r.Aigit("init")
	r.Aigit("multi", "install", "origin")
	r.Aigit("multi", "stop")
	return r
}

func sync(repos ...*kittest.Repo) {
	for _, r := range repos {
		r.Aigit("multi", "run", "--once")
	}
}

func TestBothMachinesFilterBeforeSendingAndReportMissingCapabilityAndOffline(t *testing.T) {
	t.Parallel()
	seed := repo(t)
	remote := filepath.Join(seed.Root, "remote.git")
	seed.Git("init", "--bare", "-q", "-b", "main", remote)
	seed.Git("push", "-q", remote, "main")
	a, b := machine(t, "alpha", remote), machine(t, "beta", remote)
	if old := os.Getenv(oldVersion); old != "" {
		b.Install("aigit-logs", old)
	}

	expectError(t, ask(a, "--on", "beta"), "target_not_found")
	sync(a, b, a)
	expectError(t, ask(a, "--on", "beta"), "not_registered")
	a.Aigit("logs", "--enable-remote")
	sync(a, b, a)
	expectError(t, ask(a, "--on", "beta"), "no_remote_logs")
	b.Aigit("logs", "--enable-remote")
	sync(b, a)
	id := b.Aigit("multi", "machines")["machines"].([]any)[0].(map[string]any)["machine"].(string)

	for r, label := range map[*kittest.Repo]string{a: "alpha", b: "beta"} {
		r.Write(filepath.Join(r.Dir, ".git/aigit/log/aigit-agent.jsonl"), strings.Join([]string{
			row("aigit-agent", "warn", "io", "excluded-by-level", 3),
			row("aigit-agent", "error", "io", "excluded-by-age", 120),
			row("aigit-agent", "error", "io", "excluded-by-limit", 2),
			row("aigit-agent", "error", "io", label, 1),
		}, ""))
	}
	remotely := func(r *kittest.Repo, target string) kittest.Out {
		return ask(r, "--on", target, "agent", "--level", "error", "--code", "io",
			"--since", "1h", "--grep", "claude/s1", "-n", "1")
	}
	expect(t, ask(a, "agent", "-n", "1"), "alpha")
	expect(t, ask(a, "--on", "self", "agent", "-n", "1"), "alpha")
	expectError(t, remotely(a, "beta"), "log_pending")
	expectError(t, remotely(b, "alpha"), "log_pending")
	// 一轮先发布本机现有答案，再处理新收到的请求。最后一轮让乙拉到甲上一轮发布的答案。
	sync(a, b, a, b, a, b)
	for _, r := range []*kittest.Repo{a, b} {
		if sent := r.Git("cat-file", "blob", factRef); strings.Contains(sent, "excluded-by") {
			t.Error(sent)
		}
	}
	answer := remotely(a, id[:8])
	expect(t, answer, "beta")
	if answer.JSON["earlier"] != 1.0 || answer.JSON["machine"] != id {
		t.Errorf("%v", answer.JSON)
	}
	expect(t, remotely(b, "alpha"), "alpha")
	expectError(t, remotely(a, "beta"), "log_pending")
	seed.Git("-C", remote, "update-ref", "-d", "refs/aigit/machines/"+id)
	sync(a)
	offline := remotely(a, "beta")
	expectError(t, offline, "offline")
	if message, _ := offline.JSON["message"].(string); !strings.Contains(message, "beta") {
		t.Error(message)
	}
}
