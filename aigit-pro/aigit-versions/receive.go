package main

import (
	"fmt"
	"maps"
	"slices"
	"strings"
	"time"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

type receiver struct {
	repo        *kit.Git
	center      *kit.Stream
	open        map[string]multi.Change
	local, main string
	staging     staging
	owners      map[string][]string
	closed      map[string]bool
	commits     map[string]bool
	parents     map[string][]string
	ancestry    map[string]bool
	sheets      multi.Sheets
	out         multi.Received
}

type peer struct {
	*receiver
	machine, oid   string
	sheet          *multi.Sheet
	pending        []string
	waiting, retry bool
}

func short(id string) string {
	r := []rune(id)
	return string(r[:min(len(r), 8)])
}

func (p *peer) problem(format string, args ...any) {
	p.retry = true
	p.out.Errors = append(p.out.Errors, multi.PeerError{Machine: p.machine, Text: fmt.Sprintf(format, args...), Since: time.Now().Unix()})
}

func (p *peer) record() {
	var result *multi.AppliedPeer
	if !p.retry {
		result = &multi.AppliedPeer{OID: p.oid, Main: p.main, Complete: !p.waiting}
	}
	p.out.Updates = append(p.out.Updates, [2]any{p.machine, result})
}

// 先按同一份中心快照列出所有待收版本，再逐台应用，损坏的单子单独报错。
func receive(g *kit.Git, center *kit.Stream, open map[string]multi.Change, req request, input receiveInput) (*multi.Received, error) {
	r := &receiver{
		repo: g, center: center, open: open, local: req.Machine, main: req.Main,
		owners: map[string][]string{}, closed: map[string]bool{},
		commits: map[string]bool{}, parents: map[string][]string{}, ancestry: map[string]bool{},
	}
	if err := r.staging.read(g, multi.Staging(input.Remote)); err != nil {
		return nil, err
	}
	for id, change := range open {
		owner := change.Dir.Owner(r.local)
		if owner != r.local {
			r.owners[owner] = append(r.owners[owner], id)
		}
	}
	ids := make([]string, 0, len(input.Targets))
	for _, target := range input.Targets {
		if input.Sources[target[0]] == target[1] {
			ids = append(ids, target[1])
		}
	}
	if err := r.sheets.Load(g, ids); err != nil {
		return nil, err
	}
	var planned []*peer
	unknown := map[string]bool{}
	for _, target := range input.Targets {
		machine, oid := target[0], target[1]
		if input.Sources[machine] != oid {
			continue
		}
		p := &peer{receiver: r, machine: machine, oid: oid, sheet: r.sheets.Parsed[oid]}
		if p.sheet == nil {
			planned = append(planned, p)
			continue
		}
		if m := p.sheet.Active; m != nil {
			if m.Paused {
				continue
			}
			p.plan(m.Offer.Changes, unknown)
		}
		planned = append(planned, p)
	}
	items, err := multi.Changes(center, slices.Sorted(maps.Keys(unknown)))
	if err != nil {
		return nil, err
	}
	for _, c := range items {
		if c.State == "closed" {
			r.closed[c.ID] = true
			r.staging.drop(c.ID, "")
		}
	}
	if err = r.prepareVersions(planned); err != nil {
		return nil, err
	}
	for _, p := range planned {
		if p.sheet == nil {
			p.problem("读取机器 %s 已收下的现状单失败：%s", short(p.machine), r.sheets.Errors[p.oid])
			p.record()
			continue
		}
		if m := p.sheet.Active; m != nil {
			p.checkPins(m.Offer.Pins)
			if err = p.publishVersions(m.Offer.Changes); err != nil {
				return nil, err
			}
		}
		if p.sheet.Unsupported == nil {
			if err = p.closeGone(); err != nil {
				return nil, err
			}
		}
		p.record()
	}
	if err = r.cleanup(input.Sources); err != nil {
		return nil, err
	}
	if err = r.staging.write(g); err != nil {
		return nil, err
	}
	return &r.out, nil
}

func (p *peer) plan(changes map[string]multi.ChangeEntry, unknown map[string]bool) {
	for _, id := range slices.Sorted(maps.Keys(changes)) {
		latest := changes[id].Latest
		if latest == nil {
			continue
		}
		local, known := p.open[id]
		if !known {
			unknown[id] = true
		} else if local.Latest != nil && local.Latest.Commit == *latest {
			p.staging.drop(id, "")
			continue
		}
		p.pending = append(p.pending, id)
	}
}

// 每个草稿只读一次提交头。固定版和基线只需核对类型，
// 同一对象兼有多个用途时复用已经得到的结果，包括缺失。
func (r *receiver) prepareVersions(peers []*peer) error {
	drafts, checks := map[string]bool{}, map[string]bool{}
	for _, p := range peers {
		if p.sheet == nil || p.sheet.Active == nil {
			continue
		}
		offer := p.sheet.Active.Offer
		for _, ver := range offer.Pins {
			if kit.ValidOID(ver) {
				checks[ver] = true
			}
		}
		for _, id := range p.pending {
			ver := *offer.Changes[id].Latest
			if !r.closed[id] && kit.ValidOID(ver) {
				drafts[ver] = true
			}
		}
	}
	objects, err := r.repo.ReadCommits(slices.Sorted(maps.Keys(drafts)), true)
	if err != nil {
		return err
	}
	for ver := range drafts {
		raw, ok := objects[ver]
		r.commits[ver] = ok
		if !ok {
			continue
		}
		header, _, _ := strings.Cut(string(raw), "\n\n")
		for line := range strings.SplitSeq(header, "\n") {
			if parent, ok := strings.CutPrefix(line, "parent "); ok {
				r.parents[ver] = append(r.parents[ver], parent)
			}
		}
		if parents := r.parents[ver]; len(parents) == 1 && kit.ValidOID(parents[0]) {
			checks[parents[0]] = true
		}
	}
	for id := range drafts {
		delete(checks, id)
	}
	found, err := r.repo.ReadCommits(slices.Sorted(maps.Keys(checks)), false)
	if err != nil {
		return err
	}
	for id := range checks {
		_, r.commits[id] = found[id]
	}
	// 固定版先保护，再发布。已存在的同名引用不重写。
	for _, p := range peers {
		if p.sheet != nil && p.sheet.Active != nil {
			for _, ver := range p.sheet.Active.Offer.Pins {
				if r.commits[ver] {
					r.staging.keep(multi.PinGroup(p.machine), ver)
				}
			}
		}
	}
	return r.staging.write(r.repo)
}

func (p *peer) checkPins(pins []string) {
	for _, id := range pins {
		if !p.commits[id] {
			p.problem("机器 %s 的交接固定版本尚未取到", short(p.machine))
			return
		}
	}
}

func (r *receiver) reachable(id string) (bool, error) {
	if known, ok := r.ancestry[id]; ok {
		return known, nil
	}
	if _, checked := r.commits[id]; !checked {
		if !kit.ValidOID(id) {
			return false, nil
		}
		found, err := r.repo.ReadCommits([]string{id}, false)
		if err != nil {
			return false, err
		}
		_, r.commits[id] = found[id]
	}
	if !r.commits[id] {
		return false, nil
	}
	seen, err := r.repo.IsAncestor(id, r.main)
	if err == nil {
		r.ancestry[id] = seen
	}
	return seen, err
}

func (p *peer) publishVersions(changes map[string]multi.ChangeEntry) error {
	for _, id := range p.pending {
		if p.closed[id] {
			continue
		}
		ver := *changes[id].Latest
		if !p.commits[ver] {
			p.retry = true
			continue
		}
		parents := p.parents[ver]
		if len(parents) != 1 {
			p.problem("机器 %s 的改动 %s 版本 %s 有 %d 个父提交（应为 1 个），已跳过", short(p.machine), short(id), short(ver), len(parents))
			continue
		}
		if !kit.ValidOID(parents[0]) {
			p.problem("机器 %s 的改动 %s 版本 %s 基线无效", short(p.machine), short(id), short(ver))
			continue
		}
		ready, err := p.reachable(parents[0])
		if err != nil {
			return err
		}
		if !ready {
			p.waitForBase(id, ver)
			p.staging.drop(id, ver)
			continue
		}
		if err = p.publish(id, ver, changes[id]); err != nil {
			return err
		}
	}
	return nil
}

func (p *peer) waitForBase(id, ver string) {
	p.staging.keep(id, ver)
	p.out.Waiting++
	p.waiting = true
}

func (p *peer) publish(id, ver string, entry multi.ChangeEntry) error {
	req := map[string]any{"op": "publish", "change": id, "commit": ver, "dir": entry.Dir.Publish(p.machine)}
	if entry.Head != nil {
		req["head"] = *entry.Head
	}
	refusal, err := p.center.Answer(req, nil)
	if err != nil {
		return err
	}
	if refusal == nil {
		p.out.Published = append(p.out.Published, [2]string{id, ver})
	} else if refusal.Code != "closed" {
		var data struct {
			Base *string `json:"base"`
		}
		if refusal.Code == "invalid" && kit.Decode(refusal.Data, &data) == nil && data.Base != nil {
			p.waitForBase(id, ver)
			return nil
		}
		p.problem("收机器 %s 的改动 %s 失败（%s）：%s", short(p.machine), short(id), refusal.Code, refusal.Message)
		return nil
	}
	p.staging.drop(id, "")
	return nil
}
