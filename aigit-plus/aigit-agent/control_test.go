package main

import (
	"bufio"
	"encoding/json/v2"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func controlHost(name string) {
	if mode := os.Getenv("TEST_LAUNCH"); mode != "" {
		if os.Getenv("AIGIT_CARD_ID") != "abc" || os.Getenv("AIGIT_CARD_EXECUTION") != "run1" {
			os.Exit(3)
		}
		if mode != "early" {
			fmt.Println(`{"type":"thread.started","thread_id":"s1"}`)
		}
		if mode == "ran" {
			fmt.Println(`{"type":"item.started"}`)
		}
		fmt.Println(`{"type":"turn.failed","error":{"codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":403}}}}`)
		os.Exit(1)
	}
	if path := os.Getenv("REVIEW_CALLS"); path != "" {
		prompt, _ := io.ReadAll(os.Stdin)
		file, err := os.OpenFile(path, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0600)
		if err != nil {
			panic(err)
		}
		_, _ = file.Write(append(prompt, '\n'))
		_ = file.Close()
		fmt.Println(`{"type":"thread.started","thread_id":"reviewer"}`)
		for exists(path) && !exists(path+".end") {
			if exists(path+".write") && !exists(path+".ok") {
				if _, err := fmt.Println(`{"type":"item.completed"}`); err != nil {
					panic(err)
				}
				if err := os.WriteFile(path+".ok", nil, 0600); err != nil {
					panic(err)
				}
			}
			time.Sleep(10 * time.Millisecond)
		}
		return
	}
	arg := strings.Join(os.Args[1:], " ")
	switch {
	case strings.Contains(arg, "--dump-config"):
		fmt.Println("- config: {providers: {box: {models: [{id: demo, reasoningEfforts: {high: high}}]}}}")
	case arg == "models":
		fmt.Println("demo\tDemo")
	case strings.Contains(arg, "--no-session-persistence"):
		fmt.Println(`{"type":"control_response","response":{"response":{"models":[{"value":"demo","supportedEffortLevels":["high"]}]}}}`)
		fmt.Println(`{"type":"system","subtype":"init","apiKeySource":"none"}`)
		if strings.Contains(arg, "--model=sonnet") {
			fmt.Println(`{"type":"assistant","usage_report":{"rate_limits":{"limits":[{"kind":"session","percent":100,"resets_at":4102444800},{"kind":"weekly_scoped","percent":100,"resets_at":4102444900,"scope":{"model":{"display_name":"Opus"}}}]}}}`)
		}
	case arg == "app-server":
		lines := bufio.NewScanner(os.Stdin)
		for lines.Scan() {
			var request struct {
				ID     int    `json:"id"`
				Method string `json:"method"`
			}
			if json.Unmarshal(lines.Bytes(), &request) != nil || request.ID == 0 {
				continue
			}
			result := map[string]string{
				"initialize":              `{}`,
				"model/list":              `{"data":[{"model":"linux","supportedReasoningEfforts":[{"reasoningEffort":"high"}]}]}`,
				"account/read":            `{"account":{"type":"chatgpt","accountId":"local"}}`,
				"account/rateLimits/read": `{"accountId":"local","rateLimitsByLimitId":{"codex":{"limitId":"codex","primary":{"usedPercent":75,"windowDurationMins":300,"resetsAt":4102444800}}}}`,
			}[request.Method]
			fmt.Printf(`{"id":%d,"result":%s}`+"\n", request.ID, result)
		}
	default:
		fmt.Println(map[string]string{"codex": `{"type":"thread.started","thread_id":"s1"}`, "agy": `{"event":"init","conversation_id":"s1"}`, "claude": `{"type":"system","subtype":"init","session_id":"s1"}`, "dsh": `{"type":"session","sessionId":"s1"}`}[name])
		for {
			time.Sleep(time.Hour)
		}
	}
}

func (r *rig) check(args []string, want ...string) map[string]any {
	r.t.Helper()
	var data map[string]any
	r.op(&data, args...)
	out, _ := json.Marshal(data)
	for _, s := range want {
		if !strings.Contains(string(out), s) {
			r.t.Fatalf("%v 缺 %s：%s", args, s, out)
		}
	}
	return data
}

func TestControl(t *testing.T) {
	for _, name := range rigs {
		t.Run(name, func(t *testing.T) {
			r := newRig(t, name)
			exe, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			bin := filepath.Join(r.base, "bin")
			if name != "codex" {
				r.copy(exe, filepath.Join(bin, exeName(name)))
			}
			r.scene.env = append(r.scene.env, "PATH="+bin+string(os.PathListSeparator)+os.Getenv("PATH"), "CONTROL_HOST="+name, "OPENAI_BASE_URL=")
			r.write(filepath.Join(r.base, ".codex", "models_cache.json"), `{"models":[{"slug":"demo","supported_reasoning_levels":[{"effort":"high"}]}]}`)
			r.check([]string{"hosts"}, name, "start", "resume", "stop", "models", "identify")
			r.check([]string{"models", name}, "demo", "high")
			switch name {
			case "codex":
				r.check([]string{"quota", name}, "available", `"remaining_percent":25`, `"duration_secs":18000`)
				r.write(filepath.Join(r.base, ".codex", "models_cache.json"), `{"models":[]}`)
				r.check([]string{"models", name}, "linux", "high")
			case "claude":
				r.check([]string{"quota", name}, "not_logged_in")
				r.check([]string{"quota", name, "--model", "sonnet"}, "exhausted", `"reset_at":4102444800`)
			default:
				r.check([]string{"quota", name}, `"supported":false`, "unknown")
			}
			model := "demo"
			if name == "dsh" {
				model = "box/demo"
			}
			first := []string{"start", name, "--prompt", "first", "--unattended", "--model", model, "--effort", "high", "--tags", `{"job":"1"}`, "--id", "once"}
			for _, arg := range []string{"--resume", "--session"} {
				preview := []string{"start", name, arg, "s1", "--prompt", "continue", "--dry-run", "--unattended"}
				if name == "codex" {
					preview = append(preview, "--speed", "fast")
				}
				r.check(preview, "s1", map[string]string{"codex": "--service-tier", "claude": "--resume=s1", "agy": "--conversation=s1", "dsh": "--session-id"}[name])
			}
			if name != "dsh" {
				r.check([]string{"start", name, "--dry-run"}, "program", name)
			}
			// 服务已经在运行，派工这次指定的搜索路径应当优先于服务启动时的路径。
			tools := t.TempDir()
			program := filepath.Join(tools, exeName(name))
			r.copy(exe, program)
			env, err := json.Marshal(map[string]string{"PATH": tools})
			if err != nil {
				t.Fatal(err)
			}
			preview := r.check(append(first, "--dry-run", "--env", string(env)), "program")
			if preview["plan"].(map[string]any)["program"] != program {
				t.Fatal(preview)
			}
			pid := r.check(first, r.to)["pid"]
			if pid == nil || r.check(first)["pid"] != pid {
				t.Fatal("重复启动")
			}
			r.check([]string{"sessions", "--match", `{"tags":{"job":"1"}}`}, r.to, "busy")
			r.check([]string{"events", "--match", `{"tags":{"job":"1"}}`}, r.to, "turn.start")
			// 宿主的通知可能来自启动进程的子进程。停下仍要认原来的进程组。
			if name == "claude" {
				r.env = append(r.env, fmt.Sprintf("CLAUDE_PID=%d", os.Getpid()))
			}
			r.fire(onStart, "startup")
			r.fire(onPrompt, "first")
			r.check([]string{"tag", r.to, "--set", `{"stage":"two","job":null}`}, "two")
			if old := r.check([]string{"sessions", "--match", `{"tags":{"job":"1"}}`}); len(old["sessions"].([]any)) != 0 {
				t.Fatal("标签删除后仍能匹配", old)
			}
			r.check([]string{"stop", r.to}, r.to)
			r.check([]string{"sessions"}, r.to, "idle")
			r.check([]string{"start", "--session", r.to, "--prompt", "second", "--unattended"}, r.to)
			r.check([]string{"stop", r.to, "--end"}, r.to)
			if got := r.check([]string{"sessions"}); len(got["sessions"].([]any)) != 0 {
				t.Fatal(got)
			}
			r.check([]string{"sessions", "--all"}, "ended", "two")
			rows := r.check([]string{"turns", r.to}, "first", "second", "interrupt")["turns"].([]any)
			if len(rows) != 2 {
				t.Fatal(rows)
			}
			r.check([]string{"turns", r.to, "--last", "1"}, "second")
		})
	}
}

func TestQueries(t *testing.T) {
	for _, name := range rigs {
		t.Run(name, func(t *testing.T) {
			r := newRig(t, name)
			r.fire(onStart, "startup")
			r.fire(onPrompt, "hello")
			r.fire(onWrite, "g.txt")
			r.remember(r.line("native"))
			env := map[string]string{"claude": "CLAUDE_CODE_SESSION_ID", "codex": "CODEX_THREAD_ID", "agy": "ANTIGRAVITY_ROOT_CONVERSATION_ID", "dsh": "DSH_SESSION_ID"}[name]
			r.scene.env = append(r.scene.env, env+"=s1")
			r.check([]string{"whoami"}, r.to, `"source":"host"`, `"session":"s1"`)
			r.check([]string{"tasks", r.to}, "tools")
			r.check([]string{"files", r.to}, "g.txt")
			r.check([]string{"recent", r.to}, "native")
			canDiagnose := name != "dsh"
			r.check([]string{"stop-reason", r.to}, `"state":"unknown"`, fmt.Sprintf(`"supported":%t`, canDiagnose))
			r.fire(onStop, "")
			r.kill()
			r.check([]string{"turns", r.to}, "hello", "end", "normal")
		})
	}
}

func TestSwitchInSameProcess(t *testing.T) {
	r := newRig(t, "claude")
	r.env = append(r.env, fmt.Sprintf("CLAUDE_PID=%d", os.Getpid()))
	raw := r.raw
	for i, id := range []string{"s1", "s2"} {
		r.raw = func(kind, arg string) payload {
			p := raw(kind, arg)
			p["session_id"] = id
			if kind == onWrite {
				p["tool_name"] = "Read"
			}
			return p
		}
		r.fire(onStart, []string{"startup", "clear"}[i])
		r.fire(onPrompt, "read")
		r.fire(onWrite, []string{"f.txt", "g.txt"}[i])
	}
	t.Run("currentID", func(t *testing.T) {
		if len(r.check([]string{"sessions"}, "claude/s2")["sessions"].([]any)) != 1 {
			t.Error("仍列出旧会话")
		}
	})
	t.Run("currentReads", func(t *testing.T) {
		if len(r.check([]string{"files"}, "g.txt")["files"].([]any)) != 1 {
			t.Error("仍列出旧读取")
		}
	})
}

func TestLaunchEvidence(t *testing.T) {
	r := newRig(t, "codex")
	r.scene.env = append(r.scene.env, "CONTROL_HOST=codex", "PATH="+filepath.Join(r.base, "bin")+string(os.PathListSeparator)+os.Getenv("PATH"))
	lock := filepath.Join(r.base, "run.lock")
	for _, mode := range []string{"early", "late", "ran"} {
		args := []string{"start", "codex", "--prompt", "task", "--unattended", "--speed", "fast", "--lock", lock, "--env", fmt.Sprintf(`{"AIGIT_CARD_ID":"abc","AIGIT_CARD_EXECUTION":"run1","TEST_LAUNCH":%q}`, mode)}
		if mode == "early" {
			out, err := r.try(args...)
			if err == nil || !strings.Contains(string(out), "fast_request_forbidden") {
				t.Fatalf("%v %s", err, out)
			}
			continue
		}
		start := r.check(args, "codex/s1")
		got := r.check([]string{"join", r.to, "--run", start["run"].(string)})
		if got["exit"] != float64(1) || (got["error_code"] == "fast_request_forbidden") != (mode == "late") {
			t.Fatal(got)
		}
	}
	start := r.check([]string{"start", "codex", "--prompt", "stay", "--lock", lock}, "codex/s1")
	out, err := r.try("start", "codex", "--prompt", "twice", "--lock", lock)
	if err == nil || !strings.Contains(string(out), "busy") {
		t.Fatalf("%v %s", err, out)
	}
	r.check([]string{"stop", r.to, "--end"})
	r.check([]string{"join", r.to, "--run", start["run"].(string)})
}
