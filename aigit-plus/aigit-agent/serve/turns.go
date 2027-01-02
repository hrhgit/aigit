package serve

import (
	"crypto/sha256"
	"encoding/json/v2"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync"

	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/event"
	"github.com/hrhgit/aigit/aigit-plus/aigit-agent/host"
	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 每个会话只追加自己的请求。普通事件过期时原话仍在，事件流里没有原话。
type requests struct {
	dir string
	mu  sync.RWMutex
}

type requestRow struct {
	Session    string   `json:"session"`
	Turn       string   `json:"turn"`
	Dir        string   `json:"dir"`
	Start      int64    `json:"start"`
	End        *int64   `json:"end"`
	Text       *string  `json:"text"`
	Reply      *string  `json:"reply"`
	Outcome    string   `json:"outcome"`
	Reason     *string  `json:"reason"`
	Background *bool    `json:"background"`
	Added      []string `json:"added,omitzero"`
}

type change struct {
	ID      string        `json:"id"`
	Kind    string        `json:"kind"`
	At      int64         `json:"at"`
	Session string        `json:"session"`
	Turn    string        `json:"turn"`
	Dir     string        `json:"dir"`
	Text    *string       `json:"text"`
	Result  *event.Turned `json:"result"`
}

func (q *requests) path(name string) string {
	return filepath.Join(q.dir, fmt.Sprintf("%x.jsonl", sha256.Sum256([]byte(name))))
}

func (q *requests) record(events []*event.Event) error {
	for _, e := range events {
		if e.Actor != nil || e.Late {
			continue
		}
		row := change{ID: e.ID, At: e.At / 1000, Session: e.Session, Dir: e.Dir}
		if e.Turn != nil {
			row.Turn = *e.Turn
		}
		switch {
		case e.Confirms:
			row.Kind, row.Text = "confirm", e.Big.Prompt
		case e.Type == event.TurnStart:
			row.Kind, row.Text = "start", e.Big.Prompt
		case e.Type == event.TurnAdd:
			row.Kind, row.Text = "add", e.Big.Prompt
		case e.Type == event.TurnEnd:
			result := e.Data.(event.Turned)
			row.Kind, row.Text, row.Result = "result", e.Big.Reply, &result
		case e.Type == event.SessionIdle || e.Type == event.SessionEnd:
			row.Kind = "closed"
		default:
			continue
		}
		if err := q.append(row); err != nil {
			return err
		}
	}
	return nil
}

func (q *requests) append(row change) error {
	data, err := json.Marshal(row)
	if err != nil {
		return err
	}
	q.mu.Lock()
	defer q.mu.Unlock()
	if err = os.MkdirAll(q.dir, 0700); err != nil {
		return err
	}
	f, err := os.OpenFile(q.path(row.Session), os.O_WRONLY|os.O_CREATE|os.O_APPEND, 0600)
	if err != nil {
		return err
	}
	defer func() { _ = f.Close() }()
	_, err = f.Write(append(append([]byte{'\n'}, data...), '\n'))
	return err
}

func (q *requests) read(name, dir string, since, last int64) ([]*requestRow, error) {
	q.mu.RLock()
	defer q.mu.RUnlock()
	paths := []string{q.path(name)}
	if name == "" {
		paths = nil
		entries, err := os.ReadDir(q.dir)
		if err != nil && !os.IsNotExist(err) {
			return nil, err
		}
		for _, file := range entries {
			if strings.HasSuffix(file.Name(), ".jsonl") {
				paths = append(paths, filepath.Join(q.dir, file.Name()))
			}
		}
	}
	return readTurns(paths, dir, since, last)
}
func readTurns(paths []string, dir string, since, last int64) ([]*requestRow, error) {
	var result []*requestRow
	for _, path := range paths {
		var changes []change
		var starts int64
		err := host.Backwards(path, func(raw []byte) bool {
			var row change
			if kit.Decode(raw, &row) != nil {
				return true
			}
			changes = append(changes, row)
			if row.Kind == "start" && (dir == "" || dir == row.Dir) {
				starts++
			}
			return last <= 0 || starts < last
		})
		if err != nil && !os.IsNotExist(err) {
			return nil, err
		}
		slices.Reverse(changes)
		result = append(result, assemble(changes, dir, since)...)
	}
	slices.SortStableFunc(result, func(a, b *requestRow) int { return int(a.Start - b.Start) })
	if last > 0 && int64(len(result)) > last {
		result = result[int64(len(result))-last:]
	}
	return result, nil
}

func assemble(rows []change, dir string, since int64) (out []*requestRow) {
	seen := map[string]bool{}
	var active *requestRow
	var ended *change
	closeTurn := func(at int64) {
		if active == nil {
			return
		}
		active.End = &at
		active.Outcome = "unknown"
		if ended != nil {
			active.End = &ended.At
			active.Reply = ended.Text
			active.Outcome = string(ended.Result.Outcome)
			active.Reason = ended.Result.Reason
			active.Background = ended.Result.Background
		}
		active = nil
		ended = nil
	}
	for _, row := range rows {
		if seen[row.ID] {
			continue
		}
		seen[row.ID] = true
		switch row.Kind {
		case "start":
			closeTurn(row.At)
			active = &requestRow{Session: row.Session, Turn: row.Turn, Dir: row.Dir, Start: row.At, Text: row.Text, Outcome: "running"}
			if dir == "" || dir == row.Dir {
				out = append(out, active)
			}
		case "confirm":
			if active != nil {
				active.Turn = row.Turn
				active.Start = row.At
				if row.Text != nil {
					active.Text = row.Text
				}
			}
		case "add":
			if active != nil && row.Text != nil {
				active.Added = append(active.Added, *row.Text)
				ended = nil
			}
		case "result":
			if active != nil && active.Turn == row.Turn {
				ended = &row
			}
		case "closed":
			closeTurn(row.At)
		}
	}
	return slices.DeleteFunc(out, func(row *requestRow) bool { return row.End != nil && *row.End < since })
}

func turns(c *Call) (any, error) {
	r, err := c.repo()
	if err != nil {
		return nil, err
	}
	if input, ok := c.Args["known"].(map[string]any); ok {
		return r.requests.delta(input)
	}
	name, _ := c.Args["session"].(string)
	since, _ := number(c.Args, "since")
	last, _ := number(c.Args, "last")
	agent, _ := c.Args["agent"].(string)
	if agent != "" {
		if name != "" && name != agent {
			return nil, kit.Errorf("usage", "请给出同一个会话号")
		}
		name = agent
	}
	dir, _ := c.Args["dir"].(string)
	if dir != "" && !filepath.IsAbs(dir) {
		dir = filepath.Join(c.req.Cwd, dir)
	}
	if since < 0 || last < 0 {
		return nil, kit.Errorf("usage", "时间和条数不能为负")
	}
	rows, err := r.requests.read(name, dir, since, last)
	return map[string]any{"turns": rows}, err
}

// 每个会话一份追加日志。调用方已有相同长度和修改时间的文件就不再读。
func (q *requests) delta(known map[string]any) (any, error) {
	q.mu.RLock()
	defer q.mu.RUnlock()
	entries, err := os.ReadDir(q.dir)
	if err != nil && !os.IsNotExist(err) {
		return nil, err
	}
	sources := map[string]string{}
	updates := map[string][]*requestRow{}
	hash := sha256.New()
	for _, entry := range entries {
		key := entry.Name()
		if !strings.HasSuffix(key, ".jsonl") {
			continue
		}
		info, err := entry.Info()
		if err != nil {
			return nil, err
		}
		rev := fmt.Sprintf("%d:%d", info.Size(), info.ModTime().UnixNano())
		sources[key] = rev
		_, _ = fmt.Fprintf(hash, "%s:%s\n", key, rev)
		if known[key] == rev {
			continue
		}
		rows, err := readTurns([]string{filepath.Join(q.dir, key)}, "", 0, 0)
		if err != nil {
			return nil, err
		}
		updates[key] = rows
	}
	return map[string]any{"revision": fmt.Sprintf("%x", hash.Sum(nil)), "sources": sources, "updates": updates}, nil
}
