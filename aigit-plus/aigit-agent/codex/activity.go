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

type missedSession struct{ session, dir string }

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
	// 重开会话时 Codex 可能为同一个会话留下几份记录。按会话和目录只报一次。
	var order []missedSession
	first := map[missedSession]int64{}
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
		key, since, err := missing(path, dirs, seen)
		if err != nil {
			return nil, err
		}
		if key.session == "" {
			continue
		}
		if old, ok := first[key]; ok {
			since = min(old, since)
		} else {
			order = append(order, key)
		}
		first[key] = since
	}
	var alarms []map[string]any
	for _, key := range order {
		alarms = append(alarms, map[string]any{
			"kind": "hook_missing", "session": key.session, "dir": key.dir, "since": first[key],
			"text": key.session + " 已有活动，未收到通知。运行 aigit setup --check --host codex 核对配置和信任。若检查通过但桌面版仍漏收，等本轮结束后完全退出并重开桌面应用，再用 aigit agent events 核对新会话。",
		})
	}
	return alarms, nil
}

func missing(path string, dirs map[string]int64, seen map[string]bool) (missedSession, int64, error) {
	f, err := os.Open(path)
	if os.IsNotExist(err) {
		return missedSession{}, 0, nil
	}
	if err != nil {
		return missedSession{}, 0, err
	}
	defer func() { _ = f.Close() }()
	in := bufio.NewReader(f)
	var name, dir string
	for {
		raw, err := in.ReadBytes('\n')
		if errors.Is(err, io.EOF) {
			return missedSession{}, 0, nil
		}
		if err != nil {
			return missedSession{}, 0, err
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
				return missedSession{}, 0, nil
			}
		}
		if name != "" && row.Type == "event_msg" && (row.Payload.Type == "task_complete" || row.Payload.Type == "patch_apply_end") && row.Timestamp.Unix() >= dirs[dir] {
			return missedSession{name, dir}, row.Timestamp.Unix(), nil
		}
	}
}
