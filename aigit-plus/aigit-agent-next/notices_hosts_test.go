package main

import (
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent-next/serve"
)

func (l *live) configure() {
	l.t.Helper()
	home, err := os.UserHomeDir()
	if err != nil {
		l.t.Fatal(err)
	}
	// 只借用登录和模型配置，所有会话、hook 和信任记录都放在临时目录。
	copyLocal := func(dir, name string) {
		src := filepath.Join(home, dir, name)
		if exists(src) {
			data, err := os.ReadFile(src)
			if err != nil {
				l.t.Fatal(err)
			}
			l.write(filepath.Join(l.base, dir, name), string(data))
		}
	}
	hooks := map[string]any{}
	for _, name := range serve.Hosts[l.host].Hooks() {
		command := map[string]string{"type": "command", "command": "'" + l.hookExe + "' " + l.host}
		hooks[name] = []any{map[string]any{"hooks": []any{command}}}
		if l.host == "agy" && name != "PreToolUse" && name != "PostToolUse" {
			hooks[name] = []any{command}
		}
	}
	var data []byte
	switch l.host {
	case "codex":
		dir := filepath.Join(l.base, ".codex")
		l.scene.env = append(l.scene.env, "CODEX_HOME="+dir)
		copyLocal(".codex", "auth.json")
		config, err := os.ReadFile(filepath.Join(home, ".codex", "config.toml"))
		if err != nil {
			l.t.Fatal(err)
		}
		var model strings.Builder
		for line := range strings.Lines(string(config)) {
			if strings.HasPrefix(line, "[") {
				break
			}
			if strings.HasPrefix(line, "model =") || strings.HasPrefix(line, "model_provider =") {
				model.WriteString(line)
			}
		}
		if _, rest, ok := strings.Cut(string(config), "[model_providers.magpie]"); ok {
			model.WriteString("\n[model_providers.magpie]\n" + strings.Split(rest, "\n[")[0])
		}
		l.write(filepath.Join(dir, "config.toml"), model.String())
		data, err = json.Marshal(map[string]any{"hooks": hooks})
		l.settings = filepath.Join(dir, "hooks.json")
	case "agy":
		data, err = json.Marshal(map[string]any{"aigit": hooks})
		l.settings = filepath.Join(l.dir, ".agents", "hooks.json")
		// 由底座管理进程，才能知道没有 SessionEnd 的 agy 何时离开。
		program, err := exec.LookPath("agy")
		if err != nil {
			l.t.Fatal(err)
		}
		wrapper := filepath.Join(filepath.Dir(l.exe), "agy")
		l.write(wrapper, "#!/bin/sh\nHOME='"+home+"' '"+program+"' --no-server --model=gemini-4-neon-low \"$@\" | tee '"+filepath.Join(l.base, "answer")+"'\n")
		if err := os.Chmod(wrapper, 0700); err != nil {
			l.t.Fatal(err)
		}
	case "dsh":
		dir := filepath.Join(l.base, ".dsh")
		l.scene.env = append(l.scene.env, "DSH_HOME="+dir)
		copyLocal(".dsh", "settings.yaml")
		copyLocal(".dsh", ".env")
		l.copy("dsh/bridge.mjs", filepath.Join(l.base, "bridge.mjs"))
		l.settings = filepath.Join(l.base, "patch.yaml")
		data = []byte("- insert:\n    - id: aigit-agent-next\n      name: ./bridge.mjs\n- id: agent-default-model\n  config:\n    provider: magpie-responses\n    model: codex/gpt-6.2-sol\n")
	}
	if err != nil {
		l.t.Fatal(err)
	}
	l.write(l.settings, string(data))
	if l.host == "agy" {
		l.write(filepath.Join(l.main, ".git", "info", "exclude"), ".agents/\n")
	}
}

func (l *live) identify(key, out string) string {
	l.t.Helper()
	controller := serve.Hosts[l.host].(host.Controller)
	for line := range strings.Lines(out) {
		if id := controller.SessionID([]byte(line)); id != "" {
			if old := l.ids[key]; old != "" && old != id {
				l.t.Fatalf("续开变成了另一个会话 %s", id)
			}
			l.ids[key] = id
			return out
		}
	}
	l.t.Fatalf("没有会话号：%s", out)
	return ""
}

func liveCodex(l *live, key, prompt string, resume bool) string {
	args := []string{"exec", "--json", "--dangerously-bypass-hook-trust", "--dangerously-bypass-approvals-and-sandbox", "-c", `model_reasoning_effort="low"`}
	if resume {
		args = append(args, "resume", l.ids[key])
	}
	return l.identify(key, l.launch("codex", append(args, prompt)...))
}

func liveDSH(l *live, key, prompt string, resume bool) string {
	args := []string{"headless", "--patch", l.settings, "--json", "--permission-mode", "danger-full-access", "--approval-policy", "never"}
	if resume {
		args = append(args, "--session-id", l.ids[key])
	}
	return l.identify(key, l.launch("dsh", append(args, prompt)...))
}

func liveAgy(l *live, key, prompt string, resume bool) string {
	args := []string{"start", "agy", "--prompt", prompt, "--unattended"}
	if resume {
		args = append(args, "--resume", l.ids[key])
	}
	var started struct{ Session string }
	outStart, err := l.try(args...)
	if err != nil || json.Unmarshal(outStart, &started, json.MatchCaseInsensitiveNames(true)) != nil {
		logs, _ := filepath.Glob(filepath.Join(string(l.home), "start-*.log"))
		for _, log := range logs {
			data, _ := os.ReadFile(log)
			l.t.Logf("agy: %s", data)
		}
		l.t.Fatalf("启动失败：%s", outStart)
	}
	l.ids[key] = strings.TrimPrefix(started.Session, "agy/")
	for {
		var got struct{ Sessions []serve.SessionView }
		l.ask(&got, "sessions", "--all")
		finished := false
		for _, s := range got.Sessions {
			if s.Session == started.Session && s.Phase == "ended" {
				finished = true
			}
		}
		if finished {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	out, err := os.ReadFile(filepath.Join(l.base, "answer"))
	if err != nil {
		l.t.Fatal(err)
	}
	return l.identify(key, string(out))
}

func (l *live) writeName() string {
	return map[string]string{"claude": "Write", "codex": "apply_patch", "agy": "write_file", "dsh": "write"}[l.host]
}

func (l *live) touch() string {
	if l.host == "codex" {
		return "Use apply_patch to add one line 'other' to the file f, then stop. " + quote
	}
	read := map[string]string{"claude": "Read", "agy": "read_file", "dsh": "read"}[l.host]
	return "Read the file f with the " + read + " tool, then stop. " + quote
}
