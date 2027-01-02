package main

import (
	"fmt"
	"slices"
	"strings"
	"unicode/utf8"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func hookResponse(text *string) {
	if text != nil {
		kit.Line(string(encode(object{"text": *text})))
	}
}

type hookEvent struct {
	kit.PeerEvent
	At   int64             `json:"at"`
	Tags map[string]string `json:"tags" kit:"optional"`
}

func (r repository) agentEvent() error {
	var e hookEvent
	if err := input(&e); err != nil {
		return err
	}
	if e.V != 1 || e.Dir != r.work {
		return kit.Errorf("protocol", "事件目录或版本不符")
	}
	if e.Late || e.Inferred || e.Actor != nil && e.Worker == "" {
		return nil
	}
	e.At /= 1000
	if e.Type == "turn.start" {
		return r.turnStart(e)
	}
	if e.Type == "autoland.recorded" {
		var recorded struct {
			Session  string  `json:"session"`
			Actor    *string `json:"actor" kit:"nullable"`
			Worker   string  `json:"worker" kit:"default"`
			Reported bool    `json:"reported"`
			Before   string  `json:"before"`
			After    string  `json:"after"`
		}
		if err := kit.Decode(e.Data, &recorded); err != nil {
			return err
		}
		if recorded.Worker != "" {
			recorded.Session = recorded.Worker
		}
		if recorded.Reported || recorded.Actor != nil && recorded.Worker == "" || recorded.Session == "" || confirmed(r.root, &recorded.Session, e.Dir) {
			return nil
		}
		// 命令没有报告路径，按这次记下的前后两个版本核对实际改动。
		changed, err := r.git.DiffNamesBatch([][2]string{{recorded.After, recorded.Before}})
		if err != nil || len(changed[0]) == 0 {
			return err
		}
		e.Session = recorded.Session
		return r.onWrite(e, changed[0])
	}
	if e.Type != "tool.start" {
		return nil
	}
	var tool struct {
		Paths *[]string `json:"writes" kit:"nullable"`
	}
	if err := kit.Decode(e.Data, &tool); err != nil {
		return err
	}
	if tool.Paths == nil || len(*tool.Paths) == 0 {
		return nil
	}
	if e.Worker != "" {
		e.Session = e.Worker
	}
	return r.onWrite(e, *tool.Paths)
}
func (r repository) onWrite(hook hookEvent, writes []string) error {
	who := &hook.Session
	if confirmed(r.root, who, hook.Dir) {
		hookResponse(nil)
		return nil
	}
	h := r.history()
	lock, err := r.lock()
	if err != nil {
		return err
	}
	defer lock.Unlock()
	cs, err := r.load(false)
	if err != nil {
		return err
	}
	if current := cs.current(who, hook.Dir); current != nil {
		current.remember(r.root)
		hookResponse(nil)
		return nil
	}
	paths, at, goal := h.writeGoal(writes, hook.At, who, hook.Dir)
	snap, err := h.snapshot()
	if err != nil {
		return err
	}
	id := cs.id()
	c := newCard(id, plan{Goal: &goal, Files: paths}, who, hook.Dir, value(snap.Main), at)
	// 写后补开的卡和回溯到请求开头的卡按原来的请求时间归属。
	if at == hook.At {
		c.OpenedAt = snap.boundary(c, at)
	}
	c.Auto = true
	if err = c.save(r.root); err != nil {
		return err
	}
	cs.items = slices.Insert(cs.items, 0, c)
	if err = cs.loadFacts(); err != nil {
		return err
	}
	cs.updateFacts(h)
	lines := []string{fmt.Sprintf("已自动开任务卡 %[1]s（%[2]s）；需要补充目标或边界可用 aigit card edit %[1]s …，做完用 aigit card done --result …。", id, goal)}
	rows, more := cs.related(c, false)
	for _, row := range rows {
		lines = append(lines, row.display())
	}
	if more > 0 {
		lines = append(lines, fmt.Sprintf("另有 %d 张相关任务卡，查看用 aigit card ls --related %s", more, id))
	}
	hookResponse(ptr(strings.Join(lines, "\n")))
	return nil
}

func (h *history) writeGoal(files []string, at int64, who *string, dir string) ([]string, int64, string) {
	var paths []string
	for _, raw := range files {
		p := strings.TrimSpace(raw)
		for strings.HasPrefix(p, "./") {
			p = p[2:]
		}
		if p != "" {
			paths = addUnique(paths, p)
		}
	}

	goal := ""
	for _, t := range slices.Backward(h.turns) {
		if t.Start > at || t.End != nil && at > *t.End || who != nil && t.identity() != *who || who == nil && t.Dir != dir {
			continue
		}
		at = t.Start
		for line := range strings.Lines(value(t.Text)) {
			goal = strings.Join(strings.Fields(line), " ")
			if goal != "" {
				if utf8.RuneCountInString(goal) > 120 {
					goal = clip(goal, 120) + "…"
				}
				break
			}
		}
		break
	}
	if goal == "" {
		switch len(paths) {
		case 0:
			goal = "修改代码"
		case 1:
			goal = "修改 " + paths[0]
		default:
			goal = fmt.Sprintf("修改 %s 等 %d 个文件", paths[0], len(paths))
		}
	}
	return paths, at, goal
}

func (r repository) turnStart(start hookEvent) error {
	cs, err := r.checked(nil, false)
	if err != nil {
		return err
	}
	agent := start.Session
	c := cs.current(&agent, start.Dir)
	if c != nil && c.Agent == nil && c.To != nil {
		// 只有带着本次执行号的会话才是做这张派工卡的。
		mine := false
		err = r.updateCard(c.ID, func(fresh *card) (bool, error) {
			mine = fresh.expectExecutor(ptr(start.Tags["execution"]), start.Dir, &agent) == nil
			if mine {
				fresh.Agent = &agent
			}
			*c = *fresh
			return mine, nil
		})
		if err != nil {
			return err
		}
		if !mine {
			c = nil
		}
	}
	if c != nil && c.EditPending {
		cs.notifyEdit(c)
	}
	// 卡是它自己开的，或派工内容里写过，不再复述。没开卡的会话只在第一次请求时说一次。
	if c != nil || r.history().asked(agent, start.At) {
		hookResponse(nil)
	} else {
		hookResponse(ptr("改任何代码或文件前请先开任务卡：`aigit card new --title … --goal …`（即使是很小的改动；未开卡时改文件也会自动生成任务卡）。换了一件事就另开一张，做完写一句结果：`aigit card done --result …`。只是问答不用写。"))
	}
	_, err = cs.notify(nil)
	return err
}

func (h *history) asked(agent string, before int64) bool {
	return slices.ContainsFunc(h.bySession[agent], func(t *turn) bool { return t.Start < before })
}

func (r repository) origin() error {
	var req struct {
		Protocol uint32   `json:"protocol"`
		Commits  []string `json:"commits"`
	}
	if err := input(&req); err != nil {
		return err
	}
	if req.Protocol != 1 {
		return kit.Errorf("protocol", "不支持的提交来源协议")
	}
	cs, err := r.load(true)
	if err != nil {
		return err
	}
	wanted := map[string]bool{}
	for _, id := range req.Commits {
		wanted[id] = true
	}
	if len(wanted) > 0 && slices.ContainsFunc(cs.items, func(c *card) bool { return !c.Auto && c.machine == nil }) {
		h := r.history()
		owners := h.owners(cs.items)
		snap, err := h.snapshot()
		if err != nil {
			return err
		}
		for _, ch := range snap.Changes {
			for _, l := range ch.Landings {
				if !wanted[l.MainCommit] {
					continue
				}
				for _, v := range ch.Versions {
					if v.Commit == l.Version {
						if c, _ := owners.attribute(v, ch.path()); c != nil {
							c.landed = append(c.landed, l.MainCommit)
						}
						break
					}
				}
			}
		}
	}
	commits := object{}
	for _, c := range cs.items {
		if c.Auto || c.headline() == "" {
			continue
		}
		for _, id := range c.landed {
			if wanted[id] && commits[id] == nil {
				var points []string
				for _, a := range c.Alters {
					points = append(points, "会改变约定："+a)
				}
				commits[id] = object{"name": "任务卡 " + c.ID, "text": c.headline() + "（详情 aigit card show " + c.ID + "）", "points": points}
			}
		}
	}
	kit.Line(string(encode(object{"ok": true, "protocol": 1, "commits": commits})))
	return nil
}
