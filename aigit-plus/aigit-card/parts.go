package main

import (
	"fmt"
	"slices"
	"strings"
	"sync"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

// 一张卡可以分几个模块。模块做完就落地，别的卡只等用得上的那几个。
type part struct {
	Name string `json:"name"`
	What string `json:"what"`
}

// 标记只记到哪一版为止，落没落地每次从主干核对。换机后原目录的版本查不到了，
// 由 Delivery 记下离开时已核对的交付，此时 Until 为空。
type partDone struct {
	Name     string           `json:"name"`
	At       int64            `json:"at"`
	Until    *versionBoundary `json:"until,omitzero" kit:"optional"`
	Delivery *delivery        `json:"delivery,omitzero" kit:"optional"`
	work     ledger
}

// 整张卡和每个模块各有一本交付账，按同一套规则核对。
type ledger struct {
	localDelivery         *delivery
	pending, landed, live []string
}

func parseParts(texts []string) ([]part, error) {
	var parts []part
	for _, text := range texts {
		name, what, _ := strings.Cut(text, "=")
		p := part{strings.TrimSpace(name), strings.TrimSpace(what)}
		if p.Name == "" {
			return nil, kit.Errorf("usage", "--part 要写成 名字=说明")
		}
		if slices.ContainsFunc(parts, func(o part) bool { return o.Name == p.Name }) {
			return nil, kit.Errorf("usage", "模块 %s 写了两次", p.Name)
		}
		parts = append(parts, p)
	}
	return parts, nil
}

func (p *plan) partNames() string {
	var names []string
	for _, v := range p.Parts {
		names = append(names, v.Name)
	}
	return strings.Join(names, "、")
}

func (p *plan) hasPart(name string) bool {
	return slices.ContainsFunc(p.Parts, func(v part) bool { return v.Name == name })
}

func (p *plan) requirePart(id, name string) error {
	if p.hasPart(name) {
		return nil
	}
	if len(p.Parts) == 0 {
		return kit.Errorf("no_part", "任务卡 %s 没有分模块", id)
	}
	return kit.Errorf("no_part", "任务卡 %s 没有模块 %s，现有 %s", id, name, p.partNames())
}

// --after 写成 卡号 或 卡号:模块名。
func cutAfter(ref string) (id, name string) {
	id, name, _ = strings.Cut(ref, ":")
	return id, name
}

func (c *card) donePart(name string) *partDone {
	for i := range c.PartsDone {
		if c.PartsDone[i].Name == name {
			return &c.PartsDone[i]
		}
	}
	return nil
}

// 同秒的版本用提交号判断在标记之前还是之后。
func (d *partDone) includes(v version) bool {
	return d.Until != nil && (v.Created < d.At || v.Created == d.At && slices.Contains(d.Until.Seen, v.Commit))
}

func (c *card) markPart(name string, at int64, until *versionBoundary) {
	c.PartsDone = append(slices.DeleteFunc(slices.Clone(c.PartsDone), func(d partDone) bool { return d.Name == name }), partDone{Name: name, At: at, Until: until})
}

func (c *card) resetParts() {
	for i := range c.PartsDone {
		d := &c.PartsDone[i]
		d.work = ledger{}
		if d.Until != nil && c.On == nil {
			d.work.localDelivery = &delivery{}
		}
	}
}

func (l *ledger) land(v landedVersion) {
	l.localDelivery.add(v)
	l.landed = addUnique(l.landed, v.MainCommit)
}

func (d *partDone) completed() *delivery {
	if d.Until == nil {
		return d.Delivery
	}
	if len(d.work.pending) > 0 {
		return nil
	}
	return d.work.localDelivery
}

// 发给别的机器和换机时带上核对过的交付。还没落地的模块不带过去，由接手的一方做完再标。
func (c *card) deliveredParts() []partDone {
	var parts []partDone
	for _, d := range c.PartsDone {
		if delivered := d.completed(); delivered != nil {
			parts = append(parts, partDone{Name: d.Name, At: d.At, Delivery: delivered})
		}
	}
	return parts
}

// 标记之后本卡自己又落地的新版会带上旧内容，也可以是有意改掉，都算交付。
// 没有自己的后续落地时，和整张卡一样核对别人代为落地的内容。
func (r *landingChecks) checkPart(c *card, d *partDone, ch change, own []int) *missingWork {
	pos := -1
	for _, i := range own {
		if d.includes(ch.Versions[i]) {
			pos = i
		}
	}
	if pos < 0 {
		return nil
	}
	covered := false
	for _, l := range ch.Landings {
		at := slices.IndexFunc(ch.Versions, func(v version) bool { return v.Commit == l.Version })
		if at < 0 || !slices.Contains(own, at) || at > pos && covered {
			continue
		}
		d.work.land(l)
		covered = covered || at >= pos
	}
	if covered {
		return nil
	}
	return r.checkLatest(&d.work, c.To != nil, ch, pos)
}

func (cs *cards) partStatus(c *card, name string) string {
	w := cs.worker(c)
	d := w.donePart(name)
	if d == nil {
		d = c.donePart(name)
	}
	if d == nil {
		return "waiting"
	}
	delivered := d.completed()
	if delivered == nil {
		return "waiting"
	}
	return delivered.status(cs.repository, cs.trunk)
}

// 列出每个模块到哪一步、谁在等它。
func (cs *cards) partRows(c *card) []object {
	var rows []object
	for _, p := range c.Parts {
		ref := c.ID + ":" + p.Name
		state := cs.prerequisite(ref)
		if state == "waiting" && c.State != closed && c.donePart(p.Name) == nil && cs.worker(c).donePart(p.Name) == nil {
			state = "open"
		}
		waiters := []string{}
		for _, other := range cs.items {
			if other.State == waiting && slices.Contains(other.After, ref) && cs.visible(other) {
				waiters = addUnique(waiters, other.ID)
			}
		}
		rows = append(rows, object{"name": p.Name, "what": p.What, "state": state, "waited_by": waiters})
	}
	return rows
}

func (cs *cards) partsTag(c *card) string {
	if len(c.Parts) == 0 {
		return ""
	}
	ready := 0
	for _, p := range c.Parts {
		if cs.prerequisite(c.ID+":"+p.Name) == "ready" {
			ready++
		}
	}
	return fmt.Sprintf(" · 模块落地 %d/%d", ready, len(c.Parts))
}

// 先落地再标记，标记时的界线才包含这次落地的版本。落地没成也照常标记，
// 之后落地了会自动放行。
func (r repository) landPart(c *card, dir string, names []string) (object, string) {
	var what []string
	for _, name := range names {
		for _, p := range c.Parts {
			if p.Name == name {
				what = append(what, strings.TrimSuffix(p.Name+"："+p.What, "："))
			}
		}
	}
	reply, err := command(dir, "land", "-m", strings.Join(what, "；"))
	if err != nil {
		return failure(err), "模块已标记，但这次没有落地：" + kit.AsError(err).Message + "。处理后照常落地，等它的卡会自动开工"
	}
	return reply, ""
}

func (r repository) finishParts(app *kit.App, a *action, h *history) error {
	by := &caller{execution: agentEnv("AIGIT_CARD_EXECUTION"), dir: r.work, agent: r.agent(), explicit: len(a.ids) > 0}
	cs, err := r.load(true)
	if err != nil {
		return err
	}
	c, err := cs.partOwner(a, by)
	if err != nil {
		return err
	}
	dir := c.Dir
	if dir == "" || by.agent != nil && equal(by.agent, c.Agent) {
		dir = r.work
	}
	landed, note := r.landPart(c, dir, a.parts)
	h.invalidate()
	lock, err := r.lock()
	if err != nil {
		return err
	}
	unlock := sync.OnceFunc(lock.Unlock)
	defer unlock()
	if cs, err = r.load(true); err != nil {
		return err
	}
	if c, err = cs.partOwner(a, by); err != nil {
		return err
	}
	snap, err := h.snapshot()
	if err != nil {
		return err
	}
	at := now()
	for _, name := range a.parts {
		c.markPart(name, at, snap.boundary(c, at))
	}
	c.Agent = first(c.Agent, by.agent)
	if err = c.save(r.root); err != nil {
		return err
	}
	cs.collected = false
	if _, err = cs.settle(h); err != nil {
		return err
	}
	cs.updateFacts(h)
	unlock()
	answer := cs.answerBase(h)
	answer["land"] = landed
	return cs.reportChange(app, a, h, c, answer, note)
}

func (cs *cards) partOwner(a *action, by *caller) (*card, error) {
	var c *card
	if by.explicit {
		found, err := cs.find(a.id())
		if err != nil {
			return nil, err
		}
		c = cs.worker(found)
	} else {
		c = cs.current(by.agent, by.dir)
	}
	if c == nil {
		return nil, kit.Errorf("not_found", "当前没有开着的任务卡")
	}
	if c.State == closed {
		return nil, kit.Errorf("closed", "任务卡已经结束，所有模块都已算做完")
	}
	if c.machine != nil || c.On != nil {
		return nil, kit.Errorf("remote", "任务卡在别的机器上做，模块要在那边标记")
	}
	if c.State != active {
		return nil, kit.Errorf("queued", "只有正在做的任务卡可以标记模块")
	}
	if c.To != nil && (!by.explicit || by.execution != nil) {
		if err := c.expectExecutor(by.execution, by.dir, by.agent); err != nil {
			return nil, err
		}
	}
	for _, name := range a.parts {
		if err := c.requirePart(c.ID, name); err != nil {
			return nil, err
		}
	}
	return c, nil
}
