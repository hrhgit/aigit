package agy

import (
	"cmp"
	"crypto/rand"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
)

func (Host) Identify() string {
	return cmp.Or(os.Getenv("ANTIGRAVITY_ROOT_CONVERSATION_ID"), os.Getenv("ANTIGRAVITY_CONVERSATION_ID"))
}

const wakeEnv = "AIGIT_AGY_WAKE"

// agy 的共享服务可能属于别的会话。独立启动，给进程和它的 hook
// 同一份一次性口令。agy 会从 hook 的环境中拿掉自己的那个变量。
func (Host) Prepare(cmd *exec.Cmd) {
	token := rand.Text()
	cmd.Args = append(cmd.Args, "--no-server")
	cmd.Env = append(cmd.Environ(), "ANTIGRAVITY_SERVER_CSRF_TOKEN="+token, wakeEnv+"="+token)
}

func (Host) Plan(a host.Launch) (*exec.Cmd, func(), error) {
	args := []string{"--output-format=stream-json", "--print=" + a.Prompt}
	if a.Prompt == "" {
		args = nil
	}
	if a.Unattended {
		args = append(args, "--dangerously-skip-permissions")
	}
	if a.Session != "" {
		args = append(args, "--conversation="+a.Session)
	}
	return host.Native(a, host.Options(a, args)...), nil, nil
}

func (Host) SessionID(line []byte) string {
	var row struct {
		ID string `json:"conversation_id"`
	}
	if json.Unmarshal(line, &row) != nil {
		return ""
	}
	return row.ID
}

func (Host) Models(dir string) (host.Catalog, error) {
	out, err := host.Output(dir, "agy", "", "models")
	c := host.Catalog{Complete: true}
	for line := range strings.Lines(string(out)) {
		if id, _, ok := strings.Cut(line, "\t"); ok {
			c.Add(strings.TrimSpace(id), []string{"none", "low", "medium", "high", "xhigh", "max"})
		}
	}
	return c, err
}

func (Host) Recent(t host.Target, n int) ([]host.Item, error) {
	return host.Tail(transcript(t), n, recentRow)
}

func (Host) Outputs(t host.Target, q host.OutputQuery) (host.OutputPage, error) {
	return host.ReadOutputs(transcript(t), q, recentRow, recorded)
}

func transcript(t host.Target) string {
	path := t.Address["transcript"]
	if path == "" {
		for _, app := range []string{"antigravity-cli", "antigravity"} {
			path = filepath.Join(host.Home("", ".gemini"), app, "brain", t.Session, ".system_generated", "logs", "transcript.jsonl")
			if _, err := os.Stat(path); err == nil {
				break
			}
		}
	}
	return path
}

func recentRow(raw []byte) host.HistoryRow {
	var row struct {
		Type    string `json:"type"`
		At      string `json:"created_at"`
		Content string `json:"content"`
		Calls   []struct {
			Name string `json:"name"`
			Args any    `json:"args"`
		} `json:"tool_calls"`
	}
	if json.Unmarshal(raw, &row) != nil {
		return host.HistoryRow{}
	}
	h := host.HistoryRow{At: host.Clock(row.At)}
	who := map[string]string{"USER_INPUT": "user", "PLANNER_RESPONSE": "agent"}[row.Type]
	if who == "" {
		return h
	}
	at := h.Seconds()
	h.Items = host.Content(at, who, row.Content)
	for _, call := range row.Calls {
		h.Items = append(h.Items, host.Item{Who: "tool", Tool: call.Name, Args: call.Args, At: at})
	}
	return h
}
