package main

import (
	"os"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (cs *cards) claimed() []string {
	var dirs []string
	for _, c := range cs.items {
		if c.here() && c.State != closed && c.Dir != "" {
			dirs = append(dirs, c.Dir)
		}
	}
	return dirs
}

func sameDir(a, b string) bool {
	if a == b {
		return true
	}
	x, e1 := os.Stat(a)
	y, e2 := os.Stat(b)
	return e1 == nil && e2 == nil && os.SameFile(x, y)
}

func (cs *cards) prepareDir(dir string, syncDir bool, code string) error {
	for _, used := range cs.claimed() {
		if sameDir(used, dir) {
			return kit.Errorf(code, "目录已被另一张任务卡占用")
		}
	}
	if syncDir {
		_, err := command(dir, "sync")
		return err
	}
	return nil
}

func (c *card) checkSession() error {
	if !c.hasSession() {
		return kit.Errorf("no_session", "任务卡 %s 没有可续做的原会话或工作目录", c.ID)
	}
	return nil
}

func (cs *cards) prepareAppend(id string, p *plan) error {
	prev, err := cs.find(id)
	if err != nil {
		return err
	}
	prev = cs.worker(prev)
	if prev.To == nil {
		return kit.Errorf("not_dispatched", "只能追加到派工卡，请指定一张派出去的任务卡")
	}
	if prev.State == closed && prev.Reason != done {
		return kit.Errorf("closed", "原卡已被放弃或替换，无法追加任务")
	}
	if err = prev.requireWorker(); err != nil {
		return err
	}
	if prev.Reason == done && prev.On == nil {
		if err = prev.checkSession(); err != nil {
			return err
		}
	}
	children := map[string]*card{}
	for _, c := range cs.items {
		if c.Append != nil && (c.State != closed || c.Reason == done) && cs.visible(c) {
			children[*c.Append] = c
		}
	}
	for children[prev.ID] != nil {
		child := children[prev.ID]
		delete(children, prev.ID)
		prev = cs.worker(child)
		if err = prev.requireWorker(); err != nil {
			return err
		}
	}
	p.To = prev.To
	p.On = first(prev.On, prev.machine)
	if p.On != nil && !cs.appendWorkers[*p.On] {
		return kit.Errorf("unsupported", "执行机尚未声明支持原会话追加，请更新任务卡和派工插件并同步")
	}
	p.Model = prev.Model
	p.Effort = prev.Effort
	p.Speed = prev.Speed
	p.Append = ptr(prev.ID)
	p.After = addUnique(p.After, prev.ID)
	return nil
}

func (cs *cards) appendSource(c *card) (*card, error) {
	prev, err := cs.find(*c.Append)
	if err != nil {
		return nil, err
	}
	prev = cs.worker(prev)
	if !prev.here() || prev.Reason != done || !equal(prev.To, c.To) {
		return nil, kit.Errorf("no_session", "任务卡 %s 的原会话已变更，请按当前执行机重新追加", *c.Append)
	}
	return prev, prev.checkSession()
}

func errorJSON(err error) object {
	row := failure(err)
	row["data"] = nil
	return row
}

func (cs *cards) dispatchState(ids []string) object {
	rows := object{}
	needDir := false
	for _, id := range ids {
		c, err := cs.find(id)
		if err != nil {
			rows[id] = errorJSON(err)
			continue
		}
		needDir = needDir || c.here() && c.State == waiting && c.Dir == ""
		wanted := cs.wanted(c)
		row := object{
			"ok":                true,
			"id":                c.ID,
			"wanted":            wanted,
			"dispatch_revision": c.dispatchRevision(),
			"agent":             c.Agent,
			"to":                c.To,
			"model":             c.Model,
			"dir":               c.Dir,
			"start":             c.Start,
			"order":             c.Order,
			"wait":              c.Wait,
			"message":           c.Message,
			"execution":         c.Execution,
			"result":            c.Result,
			"resume_only":       c.ResumeOnly,
			"launch":            c.launchView(),
			"state":             c.State,
		}
		if wanted && c.Append != nil && c.Dir == "" {
			row["resume_only"] = true
			prev, err := cs.appendSource(c)
			if err != nil {
				row["append_error"] = errorJSON(err)
			} else {
				row["dir"] = prev.Dir
				row["agent"] = prev.Agent
				row["append"] = prev.ID
			}
		}
		rows[id] = row
	}
	var claimed []string
	if needDir {
		claimed = cs.claimed()
	}
	return object{"ok": true, "cards": rows, "claimed": claimed}
}

func (cs *cards) start(c *card, dir string, log *string, fresh, syncDir, expect bool) error {
	if c.Append != nil && c.Dir == "" {
		prev, err := cs.appendSource(c)
		if err != nil {
			return err
		}
		if !sameDir(prev.Dir, dir) {
			return kit.Errorf("dir", "追加任务要使用原工作目录")
		}
		if err = cs.prepareDir(dir, true, "busy"); err != nil {
			return err
		}
		c.Agent = prev.Agent
		c.ResumeOnly = true
	} else if expect && c.Dir == "" {
		if err := cs.prepareDir(dir, syncDir, "changed"); err != nil {
			return err
		}
	}
	if c.ResumeOnly && (fresh || c.Agent == nil) {
		return kit.Errorf("no_session", "找不到原会话，无法按新配置续做")
	}
	dir, err := filepath.Abs(dir)
	if err != nil {
		return err
	}
	dir, err = filepath.EvalSymlinks(dir)
	if err != nil {
		return kit.SystemError(err)
	}
	received, err := cs.restore(c, dir)
	if err != nil {
		if c.claiming() && !kit.IsCode(err, "handoff_waiting") {
			e := kit.AsError(err)
			c.recordReceipt(receipt{State: "failed", Error: e.Code, Message: e.Message})
			c.pause(failed, &e.Message)
			if saveErr := c.save(cs.root); saveErr != nil {
				return saveErr
			}
		}
		return err
	}
	incoming := c.claiming()
	dir = normalize(dir)
	if c.Dir == "" || c.Message != nil && c.Log == nil {
		c.Main, err = cs.main()
		if err != nil {
			return err
		}
		c.Dir = dir
		c.Start = now()
	} else if c.Dir != dir {
		return kit.Errorf("dir", "继续时要使用原工作目录")
	}
	c.Execution = ptr(randomID(8))
	c.Launch = nil
	if incoming {
		c.Started = nil
	}
	c.dropStaleResult()
	c.Started = ptr(c.Revision)
	if fresh {
		c.Agent = nil
	}
	if received != nil {
		c.Handoff.Received = received
	}
	if incoming {
		c.recordReceipt(receipt{State: "accepted"})
	}
	c.State, c.Reason = active, none
	c.Wait = nil
	c.Log = log
	return nil
}

func (c *card) end(problem, drop, block *string) {
	if !c.here() || c.State == closed || c.State == paused {
		return
	}
	if block != nil {
		c.pause(blocked, block)
		return
	}
	var parts []string
	for _, s := range []*string{c.Result, first(problem, drop)} {
		if s != nil {
			parts = append(parts, *s)
		}
	}
	var result *string
	if text := strings.Join(parts, "\n"); text != "" {
		result = &text
	}
	if problem != nil {
		c.pause(failed, result)
		return
	}
	why := done
	if drop != nil {
		why = dropped
	}
	c.finish(why, result, c.Lessons, c.Left)
}
