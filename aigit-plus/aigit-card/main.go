package main

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"path/filepath"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func main() {
	app := kit.Start("aigit-card", "aigit card <命令>", "开任务卡、查相关改动、写结果")
	defer app.Recover()
	if err := parse(app).run(app); err != nil {
		if kit.AsError(err).Code == "closed" {
			kit.Log(kit.LevelInfo, "closed", err.Error())
		}
		app.Fail(err, "closed")
	}
}

func sayObject(app *kit.App, v object, err error) error {
	if err == nil {
		app.Say(v, string(encode(v)))
	}
	return err
}

func (a *action) run(app *kit.App) error {
	if a.name == "settings" {
		declared(app)
		return nil
	}
	start, err := app.Dir()
	if err != nil {
		return err
	}
	git, err := kit.DiscoverLocal(start)
	if err != nil {
		return err
	}
	r := repository{git: git, root: filepath.Join(git.DataDir(), "card"), work: start}
	switch a.name {
	case "aliases":
		return r.listAliases(app)
	case "install", "uninstall":
		return r.register(app, a.name == "install")
	case "status":
		return r.status(app, a.allMachines)
	case "dispatch-state":
		cs, err := r.checked(nil, true)
		if err != nil {
			return err
		}
		if err = cs.prepare(nil); err != nil {
			return err
		}
		app.Say(cs.dispatchState(a.ids), "")
		return nil
	case "follow-up":
		v, err := r.followUp(*a.agent, a.key, *a.text, a.steer, a.plan.Claims)
		return sayObject(app, v, err)
	case "_tick":
		return r.tick(nil)
	case "multi-facts":
		v, err := r.serve()
		return sayObject(app, v, err)
	}
	if strings.HasPrefix(a.name, "watch ") {
		return r.watch(app, a)
	}
	if git.WorkTree != "" {
		r.work = git.WorkTree
	} else if a.needsWorktree() {
		return kit.Errorf("not_a_worktree", "请在工作目录中运行")
	}
	switch a.name {
	case "launched":
		v, err := r.launched()
		return sayObject(app, v, err)
	case "agent-turn-start":
		return r.turnStart()
	case "agent-on-write":
		return r.onWrite()
	case "agent-origin":
		return r.origin()
	case "ls":
		if a.related == nil {
			return r.list(app, a.all, a.summary, a.revision)
		}
	}
	h := r.history()
	defer h.invalidate()
	if a.name == "ls" || a.name == "show" || a.name == "say" {
		return r.read(app, a, h)
	}
	if len(a.parts) > 0 {
		return r.finishParts(app, a, h)
	}
	return r.write(app, a, h)
}

func (a *action) needsWorktree() bool {
	switch a.name {
	case "launched", "agent-turn-start", "agent-on-write", "agent-origin", "new":
		return true
	case "edit", "done", "stop", "drop":
		return len(a.ids) == 0
	}
	return false
}

func (r repository) agent() *string {
	if r.git.WorkTree == "" {
		return nil
	}
	return kit.CurrentAgent(r.git.WorkTree)
}

func (cs *cards) answerBase(h *history) object {
	return object{"ok": true, "errors": cs.problems, "turns_available": h.available}
}

func (r repository) read(app *kit.App, a *action, h *history) error {
	cs, err := r.checkCards(h, true, true)
	if err != nil {
		return err
	}
	if a.name == "say" {
		v, err := cs.say(h, a.id(), *a.text)
		return sayObject(app, v, err)
	}
	if err = h.collect(cs); err != nil {
		return err
	}
	answer := cs.answerBase(h)
	if a.related != nil {
		c, err := cs.find(*a.related)
		if err != nil {
			return err
		}
		lines := cs.describe(c, true, answer, nil)
		app.Say(answer, strings.Join(lines, "\n"))
		return nil
	}
	c, err := cs.find(a.id())
	if err != nil {
		return err
	}
	row := h.detail(c)
	answer["card"] = row
	cs.observe(c, row)
	r.waitHint(c, row, r.daemonRunning)
	if err = cs.details(h, cs.worker(c), a.op, row); err != nil {
		return err
	}
	if a.ack {
		ack, err := r.ack(c, r.agent())
		if err != nil {
			return err
		}
		answer["acknowledged"] = ack
		if ack {
			row["report_pending"] = false
		}
	}
	if app.JSON {
		app.Say(answer, "")
		return nil
	}
	data, err := json.Marshal(row, json.Deterministic(true), jsontext.WithIndent("  "))
	if err != nil {
		return err
	}
	kit.Line(string(data))
	return nil
}
