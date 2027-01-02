package codex

import (
	"bufio"
	"encoding/json/v2"
	"errors"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"io"
	"os"
	"path/filepath"
	"time"
)

// 没收到任何通知时，从宿主本身的记录找已完成一轮或写过文件的会话。
func (Host) Missing(dirs map[string]int64, seen map[string]bool) ([]map[string]any, error) {
	files, err := filepath.Glob(filepath.Join(host.Home("CODEX_HOME", ".codex"), "sessions", "*", "*", "*", "rollout-*.jsonl"))
	if err != nil {
		return nil, err
	}
	var earliest int64
	for _, at := range dirs {
		if earliest == 0 || at < earliest {
			earliest = at
		}
	}
	if len(dirs) == 0 {
		return nil, nil
	}
	var alarms []map[string]any
	for _, path := range files {
		info, err := os.Stat(path)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if info.ModTime().Unix() < earliest {
			continue
		}
		row, err := missing(path, dirs, seen)
		if err != nil {
			return nil, err
		}
		if row != nil {
			alarms = append(alarms, row)
		}
	}
	return alarms, nil
}
func missing(path string, dirs map[string]int64, seen map[string]bool) (map[string]any, error) {
	f, err := os.Open(path)
	if os.IsNotExist(err) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	in := bufio.NewReader(f)
	var name, dir string
	for {
		raw, err := in.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return nil, nil
		}
		if err != nil {
			return nil, err
		}
		var row struct {
			Timestamp time.Time `json:"timestamp"`
			Type      string    `json:"type"`
			Payload   struct {
				ID   string `json:"id"`
				Dir  string `json:"cwd"`
				Type string `json:"type"`
			} `json:"payload"`
		}
		if json.Unmarshal(raw, &row) != nil {
			continue
		}
		if row.Type == "session_meta" {
			name, dir = "codex/"+row.Payload.ID, row.Payload.Dir
			if _, ok := dirs[dir]; !ok || seen[name] || row.Payload.ID == "" {
				return nil, nil
			}
		}
		if name != "" && row.Type == "event_msg" && (row.Payload.Type == "task_complete" || row.Payload.Type == "patch_apply_end") && row.Timestamp.Unix() >= dirs[dir] {
			return map[string]any{"kind": "hook_missing", "session": name, "dir": dir, "since": row.Timestamp.Unix(), "text": name + " 已有活动，未收到 hook，请运行 aigit setup --check --host codex"}, nil
		}
	}
}
