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
	Session string   `json:"session"`
	Dir     string   `json:"dir"`
	Phase   string   `json:"phase"`
	Last    int64    `json:"last"`
	Actors  []string `json:"actors" kit:"optional"`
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
	actors  map[string][]string
	err     error

	Files []struct {
		Session string  `json:"session"`
		Dir     string  `json:"dir"`
		Path    string  `json:"path"`
		Actor   *string `json:"actor" kit:"optional"`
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

func matchesWrite(path string, paths []string) bool {
	return len(paths) == 0 || slices.ContainsFunc(paths, func(p string) bool {
		return path == p || strings.HasPrefix(path, strings.TrimSuffix(p, "/")+"/")
	})
}

// Responsible 保留最后一次写入的子会话身份。子会话已经结束时由所属会话接手。
func (w *WriterList) Responsible(paths []string) (string, string, error) {
	names, err := w.Pick(paths, true)
	if err != nil {
		return "", "", err
	}
	name := names[0]
	for _, f := range slices.Backward(w.Files) {
		if f.Dir != w.dir || f.Session != name || !matchesWrite(f.Path, paths) {
			continue
		}
		if f.Actor != nil {
			if err := w.loadSessions(); err != nil {
				return "", "", err
			}
			if slices.Contains(w.actors[name], *f.Actor) {
				return name, *f.Actor, nil
			}
		}
		break
	}
	return name, "", nil
}

func (w *WriterList) loadSessions() error {
	if w.query == nil {
		return w.err
	}
	sessions, err := agentSessions(w.dir, w.query)
	w.err, w.query = err, nil
	w.actors = map[string][]string{}
	for _, s := range sessions {
		if s.Dir == w.dir {
			if w.current == "" {
				w.current = s.Session
			}
			w.actors[s.Session] = s.Actors
		}
	}
	return err
}

func (w *WriterList) Pick(paths []string, single bool) ([]string, error) {
	dir := w.dir
	var names []string
	for _, f := range slices.Backward(w.Files) {
		if f.Dir != dir || slices.Contains(names, f.Session) {
			continue
		}
		if !matchesWrite(f.Path, paths) {
			continue
		}
		names = append(names, f.Session)
		if single {
			break
		}
	}
	if len(names) == 0 && single {
		if err := w.loadSessions(); err != nil {
			return nil, err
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
	return WriterWhen(paths, act, "")
}

// 子会话只能在它自己的工具调用或结束时接话。
func WriterWhen(paths []string, act bool, actor string) []any {
	var when []any
	if len(paths) > 0 {
		when = append(when, map[string]any{"type": "tool.*", "path": paths})
	}
	if act || len(paths) == 0 {
		when = append(when, "turn.end")
		if actor == "" {
			when = append(when, "idle")
		}
	}
	return when
}

func SayArgs(from, key, to, text string, paths []string, act bool) []string {
	return WriterArgs(from, key, to, "", text, paths, act)
}

func WriterArgs(from, key, to, actor, text string, paths []string, act bool) []string {
	need := "read"
	if act {
		need = "act"
	}
	when, _ := json.Marshal(WriterWhen(paths, act, actor))
	args := []string{"agent", "say", "--from", from, "--key", key, "--to", to, "--text", text, "--need", need, "--when", string(when)}
	if actor != "" {
		args = append(args, "--actor", actor)
	}
	return args
}
func RecallArgs(from, key string) []string {
	return []string{"agent", "recall", "--from", from, "--key", key}
}
