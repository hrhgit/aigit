package main

import (
	"encoding/json/v2"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	"github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

type state struct {
	Format  int             `json:"format"`
	At      string          `json:"dir"`
	LastID  string          `json:"last_event"`
	DirID   string          `json:"dir_id"`
	Open    map[string]job  `json:"open"`
	Writers map[string]bool `json:"writers"`
	Author  string          `json:"author"`
	Change  string          `json:"change"`
	Version string          `json:"version"`
	Failed  map[string]bool `json:"failed"`
	Due     string          `json:"due"` // 核对通过或提交的版本，只对此版本有效
	Commit  bool            `json:"commit"`
	Ending  string          `json:"ending"` // 谁停下了、改动还没有结局。它开始新的一轮就清掉
	Asked   string          `json:"asked"`  // 已经申请过落地的版本
	Release []string        `json:"release"`
	Fault   *kit.Error      `json:"fault"` // 上一次没能记下版本的原因
	unlanded
}

type job struct {
	Run        string   `json:"run,omitempty" kit:"default"` // 本次工具对应的独立回执目录
	Receipt    receipt  `json:"receipt"`
	Proven     bool     `json:"proven"`
	Background bool     `json:"background"`
	Session    string   `json:"session"`
	Worker     string   `json:"worker,omitempty" kit:"default"`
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
	path     string
	peer     *kit.Peer
	consumed []string
}

func digest(text string) string {
	return fmt.Sprintf("%016x", kit.FNV1a64(text))
}

func statePath(repo, dir string) string {
	return filepath.Join(repo, "aigit", "autoland", digest(dir)+".json")
}

func load(p *kit.Peer, e event) (*work, error) {
	path := statePath(e.Repo, e.Dir)
	st := &state{Format: 2, At: e.Dir, Open: map[string]job{}, Writers: map[string]bool{}, Failed: map[string]bool{}}
	data, err := os.ReadFile(path)
	if err == nil {
		if st, err = decodeState(path, data); err != nil {
			return nil, err
		}
	} else if !os.IsNotExist(err) {
		return nil, err
	}
	return &work{event: e, state: st, path: path, peer: p}, nil
}

func decodeState(path string, data []byte) (*state, error) {
	st := &state{}
	if err := kit.Decode(data, st); err != nil {
		return nil, err
	}
	if st.Format != 2 {
		return nil, kit.Errorf("format", "无法读取 %s 的格式 %d", path, st.Format)
	}
	return st, nil
}

func (w *work) save() error {
	data, err := json.Marshal(w.state)
	if err != nil {
		return err
	}
	if err := kit.WriteFileAtomic(w.path, data, false); err != nil {
		return err
	}
	// 状态落盘后才能清走回执，否则中断重放时会丢结果。
	for _, ticket := range w.consumed {
		if err := os.RemoveAll(runDir(w.path, ticket)); err != nil {
			return err
		}
	}
	w.consumed = nil
	return nil
}

func handle(p *kit.Peer, e event) error {
	// 撤回的提示和这个目录的落地各记各的，一边出错不耽误另一边。
	told := undone(p, e)
	switch {
	case e.Type == "timer.fired":
		return errors.Join(told, timed(p, e))
	case strings.HasPrefix(e.Type, "aigit."):
		return errors.Join(told, decided(p, e))
	}
	w, err := load(p, e)
	if err != nil {
		if strings.HasSuffix(e.Type, ".end") {
			_, recordErr := publish(e.Dir, e.writer(), nil, nil, false)
			err = errors.Join(err, recordErr)
		}
		return errors.Join(told, err)
	}
	if w.LastID == e.ID {
		return told
	}
	if err := w.apply(); err != nil {
		return errors.Join(told, err)
	}
	w.LastID = e.ID
	return errors.Join(told, w.save())
}

func (w *work) key(kind, name string) string {
	return kind + "/" + w.Session + "\x00" + value(w.Actor) + "\x00" + name
}

func (e event) writer() string {
	if e.Worker != "" {
		return e.Worker
	}
	return e.Session
}

func (w *work) start(key string, j job, background bool) error {
	j.Session, j.Worker, j.Actor, j.Background = w.Session, w.Worker, value(w.Actor), background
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
			err = kit.WorktreeHold{Dir: w.Dir, Key: j.Hold}.For(seconds)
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
	if j.Run != "" {
		w.consumed = append(w.consumed, j.Run)
	}
	if j.Hold != "" {
		w.Release = append(w.Release, j.Hold)
	}
	return j
}

func (w *work) apply() error {
	switch w.Type {
	case "tool.start", "tool.end":
		var t tool
		if err := kit.Decode(w.Data, &t); err != nil {
			return err
		}
		if err := w.visit(t); err != nil {
			return err
		}
		return w.tool(t)
	case "task.start", "task.end":
		var t struct {
			Task    string  `json:"task"`
			Call    *string `json:"call" kit:"nullable"`
			Outcome *string `json:"outcome"`
		}
		if err := kit.Decode(w.Data, &t); err != nil {
			return err
		}
		key := w.key("task", t.Task)
		if w.Type == "task.start" {
			if _, known := w.Open[key]; known {
				return nil
			}
			call := w.key("tool", value(t.Call))
			j := w.Open[call]
			j.Call = value(t.Call)
			if j.Hold == "" {
				delete(w.Open, call)
				return w.start(key, j, true)
			}
			if !j.Background {
				if err := w.start(call, j, true); err != nil {
					return err
				}
				j = w.Open[call]
			}
			delete(w.Open, call)
			w.Open[key] = j
			return nil
		}
		finished := w.close(key)
		var ok *bool
		if result := value(t.Outcome); result == "normal" || result == "failed" {
			passed := result == "normal"
			ok = &passed
		}
		return w.record(nil, finished, ok, false)
	case "actor.start":
		return w.start(w.key("actor", ""), job{}, true)
	case "actor.end":
		w.close(w.key("actor", ""))
		if w.Worker != "" {
			delete(w.Writers, w.Worker)
			for key, j := range w.Open {
				if j.Session == w.Session && j.Actor == value(w.Actor) {
					w.close(key)
				}
			}
		}
		if !w.Inferred && len(w.Writers) == 0 && w.Ending == "" {
			w.Ending = w.writer()
		}
	case "turn.start":
		if w.Ending == w.Session {
			w.Ending = ""
		}
		return nil
	case "turn.end":
		var turn struct {
			Background *bool `json:"background" kit:"nullable"`
		}
		if err := kit.Decode(w.Data, &turn); err != nil {
			return err
		}
		if err := w.stop(turn.Background); err != nil {
			return err
		}
	case "session.end":
		for k, j := range w.Open {
			if j.Session == w.Session {
				w.close(k)
			}
		}
		delete(w.Writers, w.Session)
	default:
		return nil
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

func (w *work) tool(t tool) error {
	key := w.key("tool", value(t.Call))
	var paths []string
	if t.Writes != nil {
		for _, name := range *t.Writes {
			if filepath.IsLocal(name) {
				paths = append(paths, name)
			}
		}
		if len(paths) == 0 && w.Open[key].Session == "" && t.Command == nil {
			return nil
		}
	}
	if w.Type == "tool.start" {
		if actor := w.key("actor", ""); w.Worker != "" && w.Open[actor].Session == "" {
			if err := w.start(actor, job{}, true); err != nil {
				return err
			}
		}
		var j job
		if t.Writes == nil || len(paths) > 1 || t.Command != nil {
			j.Hold = "foreground"
		}
		if err := w.start(key, j, kit.Says(t.Background)); err != nil {
			return err
		}
		if t.Command != nil {
			j = w.Open[key]
			w.parseCheck(key, *t.Command, &j)
			if j.Receipt.Local || len(j.Checks) > 0 {
				// 没记下时不认这次检查的结果，轮末再记一次。
				if snap, err := publish(w.Dir, w.writer(), nil, nil, false); err != nil {
					w.Fault = kit.AsError(err)
				} else {
					j.Version, j.Head = snap.version(), snap.Head
					if j.Version != "" && !j.Receipt.Local && j.Receipt.Asked != "" {
						j.Run = w.ID
					}
					w.observe(snap)
				}
			} else {
				data, err := kit.Command(w.Dir, "git", "rev-parse", "HEAD").Output()
				if err != nil {
					return err
				}
				j.Head = strings.TrimSpace(string(data))
			}
			w.Open[key] = j
		}
		return nil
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
			return err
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
		if w.Type == "tool.end" && (w.Actor == nil || w.Worker != "") && (s.Published != nil || w.Author == w.writer() && w.Ending == "") {
			w.Writers[w.writer()] = true
		}
	}
}

func (w *work) record(paths []string, finished job, ok *bool, command bool) error {
	follow := len(w.Open) == 0 && len(paths) == 0
	snap, err := publish(w.Dir, w.writer(), paths, w.Release, follow)
	if err != nil {
		w.Fault = kit.AsError(err)
		if !w.stopped() {
			return nil
		}
		return w.settle(append(w.checksFailed(), recordFailed(w.Fault)))
	}
	w.Release, w.Fault = nil, nil
	if err := w.recorded(snap, paths); err != nil {
		return err
	}
	w.observe(snap)
	if w.Version == "" {
		clear(w.Writers)
		if len(w.Open) > 0 {
			return nil
		}
		return w.finished()
	}
	if command || finished.Head != "" {
		committed, err := w.committed(snap, finished.Head, command)
		if err != nil {
			return err
		}
		if committed {
			w.Due, w.Commit = w.Version, true
		}
	}
	if finished.Version == w.Version {
		w.checkResult(finished, snap.Status.Version.Base, ok)
	}
	if !w.stopped() {
		return nil
	}
	if failed := w.checksFailed(); len(failed) > 0 {
		return w.settle(append(failed, snap.unfinished()...))
	}
	if len(paths) > 0 {
		// 单文件快照不能证明没有漏报的其他改动。
		return w.record(nil, job{}, nil, false)
	}
	return w.land(snap)
}

// stopped 是大家都停下了，或这一版已经可以先落。
func (w *work) stopped() bool {
	if len(w.Open) > 0 || w.Ending == "" && w.Due == "" {
		return false
	}
	for session := range w.Writers {
		if session != w.writer() || w.Due == "" {
			return false
		}
	}
	return true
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
