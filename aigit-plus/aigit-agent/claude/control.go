package claude

import (
	"bytes"
	"encoding/json/v2"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
)

func (Host) Identify() string { return os.Getenv("CLAUDE_CODE_SESSION_ID") }

func (Host) Plan(a host.Launch) (*exec.Cmd, func(), error) {
	args := []string{"--print", "--verbose", "--output-format=stream-json"}
	if a.Prompt == "" {
		args = nil
	}
	if a.Unattended {
		args = append(args, "--dangerously-skip-permissions")
	}
	if a.Session != "" {
		args = append(args, "--resume="+a.Session)
	}
	cmd := host.Native(a, host.Options(a, args)...)
	cmd.Stdin = strings.NewReader(a.Prompt)
	return cmd, nil, nil
}

func (Host) SessionID(line []byte) string {
	var row struct {
		ID string `json:"session_id"`
	}
	if json.Unmarshal(line, &row) != nil {
		return ""
	}
	return row.ID
}

func transcript(t host.Target) string {
	if path := t.Address["transcript"]; path != "" {
		return path
	}
	paths, _ := filepath.Glob(filepath.Join(host.Home("CLAUDE_CONFIG_DIR", ".claude"), "projects", "*", t.Session+".jsonl"))
	if len(paths) == 1 {
		return paths[0]
	}
	return ""
}

func (Host) Recent(t host.Target, n int) ([]host.Item, error) {
	return host.Tail(transcript(t), n, recentRow)
}

func (Host) Outputs(t host.Target, q host.OutputQuery) (host.OutputPage, error) {
	return host.ReadOutputs(transcript(t), q, recentRow, recorded)
}

func recentRow(raw []byte) host.HistoryRow {
	var row struct {
		Type    string `json:"type"`
		At      string `json:"timestamp"`
		Side    bool   `json:"isSidechain"`
		Meta    bool   `json:"isMeta"`
		Summary bool   `json:"isCompactSummary"`
		Message struct {
			Content any `json:"content"`
		} `json:"message"`
	}
	if json.Unmarshal(raw, &row) != nil || row.Side || row.Meta || row.Summary {
		return host.HistoryRow{}
	}
	h := host.HistoryRow{At: host.Clock(row.At)}
	if who := map[string]string{"user": "user", "assistant": "agent"}[row.Type]; who != "" {
		h.Items = host.Content(h.Seconds(), who, row.Message.Content)
	}
	return h
}

func query(dir, input, model string) ([]byte, error) {
	args := []string{"--print", "--verbose", "--input-format=stream-json", "--output-format=stream-json", "--no-session-persistence", "--strict-mcp-config", `--settings={"disableAllHooks":true}`}
	if model != "" {
		args = append(args, "--model="+model)
	}
	return host.Output(dir, "claude", input+"\n", args...)
}

func (Host) Models(dir string) (host.Catalog, error) {
	out, err := query(dir, `{"type":"control_request","request_id":"1","request":{"subtype":"initialize"}}`, "")
	var c host.Catalog
	for line := range bytes.Lines(out) {
		var row struct {
			Response struct {
				Response struct {
					Models []struct {
						Value   string   `json:"value"`
						Full    string   `json:"resolvedModel"`
						Efforts []string `json:"supportedEffortLevels"`
					} `json:"models"`
				} `json:"response"`
			} `json:"response"`
		}
		if json.Unmarshal(line, &row) == nil {
			for _, m := range row.Response.Response.Models {
				c.Add(m.Value, m.Efforts)
				c.Add(m.Full, m.Efforts)
			}
		}
	}
	return c, err
}
