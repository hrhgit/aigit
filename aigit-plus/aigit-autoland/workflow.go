package main

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"hash/fnv"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type state struct {
	Format   int             `json:"format"`
	LastID   string          `json:"last_event"`
	Reply    *message        `json:"reply"`
	Notified string          `json:"notified"`
	DirID    string          `json:"dir_id"`
	Open     map[string]job  `json:"open"`
	Writers  map[string]bool `json:"writers"`
	Author   string          `json:"author"`
	Change   string          `json:"change"`
	Version  string          `json:"version"`
	Failed   map[string]bool `json:"failed"`
	Due      string          `json:"due"` // 核对通过或提交的版本，只对此版本有效
	Commit   bool            `json:"commit"`
	Ending   string          `json:"ending"` // 回合结束时有任务没结束，等最后一个结果
}

type job struct {
	Receipt    receipt  `json:"receipt"`
	Proven     bool     `json:"proven"`
	Background bool     `json:"background"`
	Session    string   `json:"session"`
	Call       string   `json:"call"`
	Actor      string   `json:"actor"`
	Hold       string   `json:"hold"`
	Head       string   `json:"head"`
	Version    string   `json:"version"`
	Checks     []string `json:"checks"`
}

type tool struct {
	Call       *string   `json:"call" kit:"nullable"`
	Command    *string   `json:"command" kit:"nullable"`
	Writes     *[]string `json:"writes" kit:"nullable"`
	Background *bool     `json:"background" kit:"nullable"`
	OK         *bool     `json:"ok"`
}

type work struct {
	event
	*state
	path    string
	release []string
}

func digest(text string) string {
	hash := fnv.New64a()
	_, _ = hash.Write([]byte(text))
	return fmt.Sprintf("%016x", hash.Sum64())
}

func load(e event) (*work, error) {
	path := filepath.Join(e.Repo, "aigit", "autoland", digest(e.Dir)+".json")
	st := &state{Format: 1, Open: map[string]job{}, Writers: map[string]bool{}, Failed: map[string]bool{}}
	data, err := os.ReadFile(path)
	if err == nil {
		if err := kit.Decode(data, st); err != nil {
			return nil, err
		}
		if st.Format != 1 {
			return nil, kit.Errorf("format", "无法读取 %s 的格式 %d", path, st.Format)
		}
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	return &work{event: e, state: st, path: path}, nil
}

func (w *work) save() error {
	data, err := json.Marshal(w.state)
	if err != nil {
		return err
	}
	return kit.WriteFileAtomic(w.path, data, false)
}

func handle(e event) (*message, error) {
	w, err := load(e)
	if err != nil {
		if strings.HasSuffix(e.Type, ".end") {
			_, recordErr := publish(e.Dir, e.Session, nil, nil, false)
			err = errors.Join(err, recordErr)
		}
		return nil, err
	}
	if w.LastID == e.ID {
		return w.Reply, nil
	}
	notice, err := w.apply()
	if err != nil {
		return nil, err
	}
	if notice != nil {
		if notice.ID == w.Notified {
			notice = nil
		} else {
			w.Notified = notice.ID
		}
	}
	w.LastID, w.Reply = e.ID, notice
	return notice, w.save()
}

func (w *work) key(kind, name string) string {
	return kind + "/" + w.Session + "\x00" + value(w.Actor) + "\x00" + name
}

func (w *work) start(key string, j job, background bool) error {
	j.Session, j.Actor, j.Background = w.Session, value(w.Actor), background
	var err error
	if background || j.Hold != "" {
		j.Hold = "aigit-autoland-" + digest(key)
		seconds, problem := w.holdDuration(background)
		if problem != nil {
			return problem
		}
		if seconds == 0 {
			j.Hold = ""
		} else {
			err = kit.Aigit(w.Dir, &holdList{}, "hold", j.Hold, "--for", strconv.Itoa(seconds), "--json")
		}
	}
	w.Open[key] = j
	return err
}

func (w *work) holdDuration(background bool) (int, error) {
	key, seconds, limit := "foregroundHold", 600, 7200
	if background {
		key, seconds, limit = "backgroundHold", 7200, 86400
	}
	g, err := kit.DiscoverLocal(w.Dir)
	if err != nil {
		return 0, err
	}
	configured, err := g.Config("aigit-agent." + strings.ToLower(key))
	if err != nil || configured == nil {
		return seconds, err
	}
	n, err := strconv.Atoi(*configured)
	if err != nil || n < 0 {
		return 0, kit.Errorf("config", "%s 需要非负秒数", key)
	}
	return min(n, limit), nil
}

func (w *work) close(key string) job {
	j := w.Open[key]
	delete(w.Open, key)
	if j.Hold != "" {
		w.release = append(w.release, j.Hold)
	}
	return j
}

func (w *work) apply() (*message, error) {
	switch w.Type {
	case "tool.start", "tool.end":
		var t tool
		if err := kit.Decode(w.Data, &t); err != nil {
			return nil, err
		}
		if err := w.visit(t); err != nil {
			return nil, err
		}
		return w.tool(t)
	case "task.start", "task.end":
		var t struct {
			Task    string  `json:"task"`
			Call    *string `json:"call" kit:"nullable"`
			Outcome *string `json:"outcome"`
		}
		if err := kit.Decode(w.Data, &t); err != nil {
			return nil, err
		}
		key := w.key("task", t.Task)
		if w.Type == "task.start" {
			if _, known := w.Open[key]; known {
				return nil, nil
			}
			call := w.key("tool", value(t.Call))
			j := w.Open[call]
			j.Call = value(t.Call)
			if j.Hold == "" {
				delete(w.Open, call)
				return nil, w.start(key, j, true)
			}
			if !j.Background {
				if err := w.start(call, j, true); err != nil {
					return nil, err
				}
				j = w.Open[call]
			}
			delete(w.Open, call)
			w.Open[key] = j
			return nil, nil
		}
		finished := w.close(key)
		var ok *bool
		if result := value(t.Outcome); result == "normal" || result == "failed" {
			passed := result == "normal"
			ok = &passed
		}
		return w.record(nil, finished, ok, false)
	case "actor.start":
		return nil, w.start(w.key("actor", ""), job{}, true)
	case "actor.end":
		w.close(w.key("actor", ""))
		if !w.Inferred && len(w.Writers) == 0 && w.Ending == "" {
			w.Ending = w.Session
		}
	case "turn.end":
		var turn struct {
			Background *bool `json:"background" kit:"nullable"`
		}
		if err := kit.Decode(w.Data, &turn); err != nil {
			return nil, err
		}
		if err := w.stop(turn.Background); err != nil {
			return nil, err
		}
	case "session.end":
		for k, j := range w.Open {
			if j.Session == w.Session {
				w.close(k)
			}
		}
		delete(w.Writers, w.Session)
	default:
		return nil, nil
	}
	return w.record(nil, job{}, nil, false)
}

func (w *work) stop(background *bool) error {
	delete(w.Writers, w.Session)
	if !w.Inferred {
		w.Ending = w.Session
	}
	key := w.key("background", "")
	hasTask := false
	for k, j := range w.Open {
		if j.Session != w.Session {
			continue
		}
		if strings.HasPrefix(k, "task/") {
			hasTask = true
		}
		if strings.HasPrefix(k, "tool/") && j.Actor == "" && (strings.HasSuffix(k, "\x00") && !j.Background || j.Background && background != nil && !*background) {
			w.close(k)
		}
	}
	if kit.Says(background) && !hasTask {
		return w.start(key, job{}, true)
	}
	if background != nil {
		w.close(key)
	}
	return nil
}

func (w *work) tool(t tool) (*message, error) {
	key := w.key("tool", value(t.Call))
	var paths []string
	if t.Writes != nil {
		for _, name := range *t.Writes {
			if filepath.IsLocal(name) {
				paths = append(paths, name)
			}
		}
		if len(paths) == 0 && w.Open[key].Session == "" && t.Command == nil {
			return nil, nil
		}
	}
	if w.Type == "tool.start" {
		var j job
		if t.Writes == nil || len(paths) > 1 || t.Command != nil {
			j.Hold = "foreground"
		}
		if err := w.start(key, j, kit.Says(t.Background)); err != nil {
			return nil, err
		}
		if t.Command != nil {
			j = w.Open[key]
			w.parseCheck(key, *t.Command, &j)
			if j.Receipt.Local || len(j.Checks) > 0 {
				snap, err := publish(w.Dir, w.Session, nil, nil, false)
				if err != nil {
					return nil, err
				}
				j.Version, j.Head = snap.version(), snap.Head
				w.observe(snap)
			} else {
				data, err := kit.Command(w.Dir, "git", "rev-parse", "HEAD").Output()
				if err != nil {
					return nil, err
				}
				j.Head = strings.TrimSpace(string(data))
			}
			w.Open[key] = j
		}
		return nil, nil
	}
	j := w.Open[key]
	if kit.Says(t.Background) && !w.Inferred && (t.OK == nil || *t.OK) {
		// task.start 由只听的一路送来，可能先于这次 tool.end。
		for name, running := range w.Open {
			if strings.HasPrefix(name, w.key("task", "")) && running.Call == value(t.Call) {
				return w.record(paths, job{}, nil, false)
			}
		}
		if err := w.start(key, j, true); err != nil {
			return nil, err
		}
		return w.record(paths, job{}, nil, false)
	}
	w.close(key)
	return w.record(paths, j, t.OK, t.Command != nil && !w.Inferred)
}

func (w *work) observe(s snapshot) {
	if s.version() == "" || w.Change != s.Status.Change.ID || w.DirID != s.DirID {
		w.Change, w.Author = "", ""
		clear(w.Failed)
		if s.version() != "" {
			w.Change = s.Status.Change.ID
		}
	}
	w.DirID, w.Version = s.DirID, s.version()
	if w.Version != w.Due {
		w.Due = ""
		w.Commit = false
	}
	if w.Version != "" {
		if author := value(s.Status.Version.Who.Agent); author != "" {
			w.Author = author
		}
		if w.Type == "tool.end" && w.Actor == nil && (s.Published != nil || w.Author == w.Session && w.Ending == "") {
			w.Writers[w.Session] = true
		}
	}
}

func (w *work) record(paths []string, finished job, ok *bool, command bool) (*message, error) {
	follow := len(w.Open) == 0 && len(paths) == 0
	snap, err := publish(w.Dir, w.Session, paths, w.release, follow)
	if err != nil {
		return nil, err
	}
	w.observe(snap)
	if w.Version == "" {
		clear(w.Writers)
		if len(w.Open) == 0 {
			w.Ending = ""
		}
		return nil, nil
	}
	if command || finished.Head != "" {
		committed, err := w.committed(snap, finished.Head, command)
		if err != nil {
			return nil, err
		}
		if committed {
			w.Due, w.Commit = w.Version, true
		}
	}
	if finished.Version == w.Version && ok != nil {
		w.result(finished, snap.Status.Version.Base, *ok)
	}
	if len(w.Open) > 0 || (w.Ending == "" && w.Due == "") {
		return nil, nil
	}
	for session := range w.Writers {
		if session != w.Session || w.Due == "" {
			return nil, nil
		}
	}
	if !w.Commit && len(w.Failed) > 0 {
		return nil, nil
	}
	if len(paths) > 0 {
		// 单文件快照不能证明没有漏报的其他改动。
		return w.record(nil, job{}, nil, false)
	}
	return w.land(snap)
}

func (w *work) committed(s snapshot, before string, command bool) (bool, error) {
	if before == "" && command {
		var t struct {
			Commands *[][]string `json:"commands" kit:"nullable"`
		}
		if err := kit.Decode(w.Data, &t); err != nil {
			return false, err
		}
		if t.Commands == nil || !slices.ContainsFunc(*t.Commands, func(cmd []string) bool { return len(cmd) > 1 && cmd[0] == "git" && slices.Contains(cmd, "commit") }) {
			return false, nil
		}
	}
	if before != "" && s.Head != before && command {
		// 解决冲突后产生的合并提交本身不提供标题，沿用尚未落地的本地提交。
		var t struct {
			Commands *[][]string `json:"commands" kit:"nullable"`
		}
		if err := kit.Decode(w.Data, &t); err != nil {
			return false, err
		}
		if t.Commands != nil && slices.ContainsFunc(*t.Commands, func(cmd []string) bool {
			return len(cmd) > 1 && (cmd[0] == "aigit" && cmd[1] == "sync" || cmd[0] == "git" && cmd[1] == "merge")
		}) {
			before = ""
		}
	}
	if s.Head == before || s.Head == s.Main || s.Head == s.Status.Version.Base {
		return false, nil
	}
	title, err := subject(w.Dir, s, before)
	return title != "", err
}
