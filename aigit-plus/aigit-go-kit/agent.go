package kit

import (
	"encoding/json/v2"
	"slices"
	"strings"
)

// AgentTurn 使用底座给出的完整地址。要展示宿主和原号时在调用处拆开。
type AgentTurn struct {
	Session string  `json:"session"`
	Dir     string  `json:"dir"`
	Start   int64   `json:"start"`
	End     *int64  `json:"end" kit:"nullable"`
	Text    *string `json:"text" kit:"nullable"`
	Reply   *string `json:"reply" kit:"nullable"`
	Outcome string  `json:"outcome"`
}

func (t AgentTurn) State() string {
	switch t.Outcome {
	case "normal":
		return "done"
	case "running", "failed":
		return t.Outcome
	}
	return "unknown"
}

type AgentSession struct {
	Session string `json:"session"`
	Dir     string `json:"dir"`
	Phase   string `json:"phase"`
	Last    int64  `json:"last"`
}

func AgentSessions(dir string) ([]AgentSession, error) {
	return agentSessions(dir, Aigit)
}

func agentSessions(dir string, run AgentQuery) ([]AgentSession, error) {
	var answer struct {
		Sessions []AgentSession `json:"sessions"`
	}
	err := run(dir, &answer, "agent", "sessions", "--json")
	return answer.Sessions, err
}

// Writers 在目标目录里按最后写入的先后挑人。需要单个负责人时，找不到写入者才看当前会话。
func Writers(dir string, paths []string, single bool) ([]string, error) {
	writers, err := ReadWriters(dir, Aigit)
	if err != nil {
		return nil, err
	}
	return writers.Pick(paths, single)
}

type AgentQuery func(dir string, into any, args ...string) error

// WriterList 在同一批通知中只查询一次文件和会话。
type WriterList struct {
	dir     string
	query   AgentQuery
	current string
	err     error

	Files []struct {
		Session string `json:"session"`
		Dir     string `json:"dir"`
		Path    string `json:"path"`
	} `json:"files"`
}

func ReadWriters(dir string, run AgentQuery) (*WriterList, error) {
	var list WriterList
	if err := run(dir, &list, "agent", "files", "--wrote", "--json"); err != nil {
		return nil, err
	}
	list.dir, list.query = dir, run
	return &list, nil
}

func (w *WriterList) Pick(paths []string, single bool) ([]string, error) {
	dir := w.dir
	var names []string
	for _, f := range slices.Backward(w.Files) {
		if f.Dir != dir || slices.Contains(names, f.Session) {
			continue
		}
		if len(paths) > 0 && !slices.ContainsFunc(paths, func(p string) bool { return f.Path == p || strings.HasPrefix(f.Path, strings.TrimSuffix(p, "/")+"/") }) {
			continue
		}
		names = append(names, f.Session)
		if single {
			break
		}
	}
	if len(names) == 0 && single {
		if w.query != nil {
			sessions, err := agentSessions(dir, w.query)
			w.err, w.query = err, nil
			for _, s := range sessions {
				if s.Dir == dir {
					w.current = s.Session
					break
				}
			}
		}
		if w.err != nil {
			return nil, w.err
		}
		if w.current != "" {
			return []string{w.current}, nil
		}
	}
	if len(names) == 0 {
		return nil, Errorf("no_session", "%s 里没有相应的会话", dir)
	}
	return names, nil
}

func DeliveryWhen(paths []string, act bool) []any {
	var when []any
	if len(paths) > 0 {
		when = append(when, map[string]any{"type": "tool.*", "path": paths})
	}
	if act || len(paths) == 0 {
		when = append(when, "turn.end", "idle")
	}
	return when
}

func SayArgs(from, key, to, text string, paths []string, act bool) []string {
	need := "read"
	if act {
		need = "act"
	}
	when, _ := json.Marshal(DeliveryWhen(paths, act))
	return []string{"agent", "say", "--from", from, "--key", key, "--to", to, "--text", text, "--need", need, "--when", string(when)}
}
func RecallArgs(from, key string) []string {
	return []string{"agent", "recall", "--from", from, "--key", key}
}
