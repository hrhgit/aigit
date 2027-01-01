package main

import (
	"encoding/json/jsontext"
	"fmt"
	"os"
	"path/filepath"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

const longHold = 365 * 24 * 60 * 60

func (e *experiment) worktreeHold(dir string) kit.WorktreeHold {
	return kit.WorktreeHold{Dir: dir, Key: e.hold()}
}

func (r *repo) trial(o options) error {
	all, err := r.experiments()
	if err != nil {
		return err
	}
	if o.action == "" || o.action == "list" {
		r.list(all)
		return nil
	}
	s, err := r.workStatus()
	if err != nil {
		return err
	}
	if o.action == "start" && r.GitDir == r.CommonDir && s.Mirror != nil && s.Mirror.Branch != nil && value(s.Branch) == "refs/heads/"+*s.Mirror.Branch {
		return kit.Errorf("main_checkout", "主检出上的提交会直接进入主干，请用 aigit connect 另开工作目录")
	}
	if s.DirID == nil {
		return kit.Errorf("not_connected", "请先用 aigit connect 接入独立的工作目录")
	}
	var active *experiment
	for _, e := range all {
		if e.Outcome == nil && e.first().DirID == *s.DirID {
			active = e
			break
		}
	}
	if o.action == "start" {
		if active != nil {
			return kit.Errorf("experiment_active", "当前工作目录已有进行中的实验")
		}
		if s.Status != nil {
			q := s.Status.Queue
			if q != nil && q.Kind == "land" && (q.State == "queued" || q.State == "waiting") {
				return kit.Errorf("queued", "当前工作目录有落地正在排队，请先处理队列条目")
			}
		}
		if err := s.idle(); err != nil {
			return err
		}
		if s.conflicted() {
			return startConflict()
		}
		return r.startTrial(*s.DirID, o.topic)
	}
	if active == nil {
		return kit.Errorf("no_experiment", "当前工作目录没有进行中的实验")
	}
	switch {
	case o.action == "save":
		w, err := r.openWork()
		if err != nil {
			return err
		}
		defer w.close()
		n, err := w.appendVersion(active, o.topic)
		if err != nil {
			return err
		}
		r.app.Say(map[string]any{"ok": true, "experiment": active.ID, "version": n}, fmt.Sprintf("已保存实验第 %d 版", n))
		return nil
	case o.land:
		return r.land(active, o.message)
	case o.none:
		return r.discard(active)
	default:
		return r.switchTo(active, o.number, o.action == "end")
	}
}
func startConflict() error {
	return kit.Errorf("conflict", "当前工作目录有未解冲突，请先处理冲突")
}
func (r *repo) startTrial(dir string, topic *string) error {
	temp, err := os.MkdirTemp("", "exp-")
	if err != nil {
		return err
	}
	defer func() { _ = os.Remove(temp) }()
	e := experiment{ID: filepath.Base(temp)}
	if err := e.worktreeHold(r.root).For(longHold); err != nil {
		return err
	}
	err = r.saveFirst(&e, dir, topic)
	if err != nil {
		_ = e.worktreeHold(r.root).Release()
		return err
	}
	r.app.Say(map[string]any{"ok": true, "experiment": e.ID, "version": 0, "hold": e.hold()}, "已占住目录并保存实验第 0 版")
	return nil
}
func (r *repo) saveFirst(e *experiment, dir string, topic *string) error {
	w, err := r.openWork()
	if err != nil {
		return err
	}
	defer w.close()
	if w.conflicted {
		return startConflict()
	}
	commit, err := w.versionCommit(0, dir, topic, nil)
	if err != nil {
		return err
	}
	return r.update(fmt.Sprintf("create %s %s\ncreate %s %s\n", e.ref("0"), commit, activeRef(dir), commit))
}
func (r *repo) changeVersion(e *experiment, n uint64) ([]string, *uint64, error) {
	v, ok := e.Versions[n]
	if !ok {
		return nil, nil, kit.Errorf("version", "没有实验第 %d 版", n)
	}
	w, err := r.openWork()
	if err != nil {
		return nil, nil, err
	}
	defer w.close()
	base, err := r.tree(v.Base)
	if err != nil {
		return nil, nil, err
	}
	current, err := r.tree(w.base)
	if err != nil {
		return nil, nil, err
	}
	target, err := r.merge(base, v.Tree, current)
	if err != nil {
		return nil, nil, err
	}
	var saved *uint64
	known := false
	for _, old := range e.Versions {
		if old.Tree == w.tree && old.Base == w.base {
			known = true
			break
		}
	}
	if !known {
		result := "切换前自动保存"
		n, err := w.appendVersion(e, &result)
		if err != nil {
			return nil, nil, err
		}
		saved = &n
	}
	files, err := w.apply(target, "")
	return files, saved, err
}
func (r *repo) switchTo(e *experiment, n uint64, selecting bool) error {
	if selecting {
		if err := e.worktreeHold(r.root).For(longHold); err != nil {
			return err
		}
	}
	files, saved, err := r.changeVersion(e, n)
	if err != nil {
		return err
	}
	text := fmt.Sprintf("已切换到实验第 %d 版", n)
	if saved != nil {
		text = fmt.Sprintf("已自动保存实验第 %d 版\n", *saved) + text
	}
	var sync jsontext.Value
	if selecting {
		if err := r.update(fmt.Sprintf("update %s %s\n", e.ref("selected"), e.Versions[n].Commit)); err != nil {
			return err
		}
		sync, err = r.sync()
		if err != nil {
			return err
		}
		text += "，已并入主干，目录仍占着。请重新验证，再运行 aigit line try end --land"
	} else if e.Selected != nil {
		if err := r.update(fmt.Sprintf("delete %s %s\n", e.ref("selected"), *e.Selected)); err != nil {
			return err
		}
	}
	r.app.Say(map[string]any{"ok": true, "experiment": e.ID, "version": n, "auto_saved": saved, "files": files, "sync": sync}, text)
	return nil
}
func (r *repo) sync() (jsontext.Value, error) {
	data, code, err := kit.AigitOutput(r.root, "sync", "--json")
	if err != nil {
		return nil, err
	}
	var result struct {
		OK      bool      `json:"ok"`
		Pending *[]string `json:"pending"`
		Error   *string   `json:"error"`
		Message *string   `json:"message"`
	}
	if err := kit.Decode(data, &result); err != nil {
		return nil, err
	}
	if code == 0 && result.OK {
		return data, nil
	}
	if result.Pending != nil && len(*result.Pending) > 0 {
		return nil, failure("conflict", "实验版已切换，目录仍占着；请运行 aigit merge 解冲突，再重新验证", *result.Pending)
	}
	if result.Error == nil {
		return nil, kit.Errorf("sync", "并入主干失败，目录仍占着，请运行 aigit status")
	}
	return nil, kit.Errorf(*result.Error, "%s", value(result.Message))
}
func (r *repo) discard(e *experiment) error {
	files, saved, err := r.changeVersion(e, 0)
	if err != nil {
		return err
	}
	if err := e.worktreeHold(r.root).Release(); err != nil {
		return err
	}
	if err := r.finish(e, "ended-none", e.first().Commit); err != nil {
		return err
	}
	text := "已回到第 0 版，实验结束"
	if saved != nil {
		text = fmt.Sprintf("已自动保存实验第 %d 版。", *saved) + text
	}
	r.app.Say(map[string]any{"ok": true, "experiment": e.ID, "version": 0, "outcome": "none", "auto_saved": saved, "files": files}, text)
	return nil
}
func (r *repo) land(e *experiment, message *string) error {
	if e.Selected == nil {
		return kit.Errorf("select", "请先运行 aigit line try end <版号>，并在并入主干后验证")
	}
	s, err := r.workStatus()
	if err != nil {
		return err
	}
	if err := s.idle(); err != nil {
		return err
	}
	args := []string{"land"}
	if message != nil {
		args = append(args, "-m", *message)
	}
	if err := e.worktreeHold(r.root).Release(); err != nil {
		return err
	}
	var report jsontext.Value
	if err := kit.Aigit(r.root, &report, append(args, "--json")...); err != nil {
		if restore := e.worktreeHold(r.root).For(longHold); restore != nil {
			return restore
		}
		return err
	}
	if err := r.finish(e, "ended-land", *e.Selected); err != nil {
		return err
	}
	var landed struct {
		Entry *struct {
			State string `json:"state"`
		} `json:"entry"`
	}
	if err := kit.Decode(report, &landed); err != nil {
		return err
	}
	text := "实验结束，内容还在等落地前检查，通过后自动落地"
	if landed.Entry != nil && (landed.Entry.State == "landed" || landed.Entry.State == "noop") {
		text = "已落地，实验结束"
	}
	r.app.Say(map[string]any{"ok": true, "experiment": e.ID, "outcome": "chosen", "land": report}, text)
	return nil
}
