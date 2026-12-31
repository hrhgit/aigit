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
	repo                *kit.Git
	center              *kit.Stream
	open                map[string]multi.Change
	local, main, prefix string
	staging             map[string]string
	ancestry            map[[2]string]bool
	sheets              multi.Sheets
	out                 multi.Received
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
		prefix: multi.Staging(input.Remote), ancestry: make(map[[2]string]bool),
	}
	var err error
	r.staging, err = g.ListRefs(r.prefix)
	if err != nil {
		return nil, err
	}
	ids := make([]string, 0, len(input.Targets))
	for _, target := range input.Targets {
		ids = append(ids, target[1])
	}
	if err = r.sheets.Load(g, ids); err != nil {
		return nil, err
	}
	var planned []*peer
	for _, target := range input.Targets {
		machine, oid := target[0], target[1]
		p := &peer{receiver: r, machine: machine, oid: oid, sheet: r.sheets.Parsed[oid]}
		if why := r.sheets.Errors[oid]; why != nil {
			p.problem("读取机器 %s 已收下的现状单失败：%s", short(machine), why)
			p.record()
			continue
		}
		if m := p.sheet.Active; m != nil {
			if m.Paused {
				continue
			}
			if err = p.plan(m.Offer.Changes); err != nil {
				return nil, err
			}
		}
		planned = append(planned, p)
	}
	for _, p := range planned {
		if m := p.sheet.Active; m != nil {
			if err = p.keepPins(m.Offer.Pins); err != nil {
				return nil, err
			}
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
	return &r.out, nil
}

func (p *peer) plan(changes map[string]multi.ChangeEntry) error {
	var check []string
	for _, id := range slices.Sorted(maps.Keys(changes)) {
		latest := changes[id].Latest
		if latest == nil {
			continue
		}
		local, known := p.open[id]
		if !known {
			check = append(check, id)
		} else if local.Latest != nil && local.Latest.Commit == *latest {
			if err := p.dropStaging(id, ""); err != nil {
				return err
			}
			continue
		}
		p.pending = append(p.pending, id)
	}
	items, err := multi.Changes(p.center, check)
	if err != nil {
		return err
	}
	closed := map[string]bool{}
	for _, c := range items {
		if c.State == "closed" {
			closed[c.ID] = true
			if err = p.dropStaging(c.ID, ""); err != nil {
				return err
			}
		}
	}
	p.pending = slices.DeleteFunc(p.pending, func(id string) bool { return closed[id] })
	return nil
}

func (r *receiver) dropStaging(id, keep string) error {
	prefix := r.prefix + id + "/"
	for ref := range r.staging {
		if strings.HasPrefix(ref, prefix) && ref != prefix+keep {
			if _, err := r.repo.Run(nil, "update-ref", "-d", ref); err != nil {
				return err
			}
			delete(r.staging, ref)
		}
	}
	return nil
}

func (r *receiver) stage(ref, oid string) error {
	if _, err := r.repo.Run(nil, "update-ref", ref, oid); err != nil {
		return err
	}
	r.staging[ref] = oid
	return nil
}

func (p *peer) keepPins(pins []string) error {
	missing, err := p.repo.MissingCommits(pins)
	if err != nil {
		return err
	}
	for _, id := range pins {
		ref := p.prefix + multi.PinGroup(p.machine) + "/" + id
		if !missing[id] && p.staging[ref] != id {
			if err = p.stage(ref, id); err != nil {
				return err
			}
		}
	}
	if len(missing) > 0 {
		p.problem("机器 %s 的交接固定版本尚未取到", short(p.machine))
	}
	return nil
}

func (r *receiver) reachable(id, main string) (bool, error) {
	// 同一批草稿常用相同基线，只查一次。
	pair := [2]string{id, main}
	if known, ok := r.ancestry[pair]; ok {
		return known, nil
	}
	missing, err := r.repo.MissingCommits([]string{id})
	if err != nil || missing[id] {
		return false, err
	}
	seen, err := r.repo.IsAncestor(id, main)
	if err == nil {
		r.ancestry[pair] = seen
	}
	return seen, err
}

func (p *peer) publishVersions(changes map[string]multi.ChangeEntry) error {
	ids := make([]string, 0, len(p.pending))
	for _, id := range p.pending {
		ids = append(ids, *changes[id].Latest)
	}
	missing, err := p.repo.MissingCommits(ids)
	if err != nil {
		return err
	}
	var present []string
	for _, id := range ids {
		if !missing[id] {
			present = append(present, id)
		}
	}
	objects, err := p.repo.ObjectSpecs(present)
	if err != nil {
		return err
	}
	index := 0
	for i, id := range p.pending {
		ver := ids[i]
		if missing[ver] {
			p.retry = true
			continue
		}
		raw := objects[index]
		index++
		header, _, _ := strings.Cut(string(raw), "\n\n")
		var parents []string
		for line := range strings.SplitSeq(header, "\n") {
			if parent, ok := strings.CutPrefix(line, "parent "); ok {
				parents = append(parents, parent)
			}
		}
		if len(parents) != 1 {
			p.problem("机器 %s 的改动 %s 版本 %s 有 %d 个父提交（应为 1 个），已跳过", short(p.machine), short(id), short(ver), len(parents))
			continue
		}
		ref := p.prefix + id + "/" + ver
		ready, err := p.reachable(parents[0], p.main)
		if err != nil {
			return err
		}
		if !ready {
			if err = p.waitForBase(ref, ver); err != nil {
				return err
			}
			if err = p.dropStaging(id, ver); err != nil {
				return err
			}
			continue
		}
		if err = p.publish(id, ver, ref, changes[id]); err != nil {
			return err
		}
	}
	return nil
}

func (p *peer) waitForBase(ref, ver string) error {
	if err := p.stage(ref, ver); err != nil {
		return err
	}
	p.out.Waiting++
	p.waiting = true
	return nil
}

func (p *peer) publish(id, ver, ref string, entry multi.ChangeEntry) error {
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
			return p.waitForBase(ref, ver)
		}
		p.problem("收机器 %s 的改动 %s 失败（%s）：%s", short(p.machine), short(id), refusal.Code, refusal.Message)
		return nil
	}
	if _, err = p.repo.Run(nil, "update-ref", "-d", ref); err != nil {
		return err
	}
	delete(p.staging, ref)
	return p.dropStaging(id, "")
}

// 重新核对写入后的引用。任一仍在使用的远端抄本损坏时保留暂存。
func (r *receiver) cleanup(sources map[string]string) error {
	staging, err := r.repo.ListRefs(r.prefix)
	if err != nil || len(staging) == 0 {
		return err
	}
	var ids []string
	for machine, oid := range sources {
		if machine != r.local {
			ids = append(ids, oid)
		}
	}
	if err = r.sheets.Load(r.repo, ids); err != nil {
		return err
	}
	for machine, oid := range sources {
		if machine == r.local {
			continue
		}
		sheet := r.sheets.Parsed[oid]
		if sheet == nil {
			return nil
		}
		if m := sheet.Active; m != nil {
			for _, ver := range m.Offer.Pins {
				delete(staging, r.prefix+multi.PinGroup(machine)+"/"+ver)
			}
			for id, c := range m.Offer.Changes {
				if c.Latest != nil {
					delete(staging, r.prefix+id+"/"+*c.Latest)
				}
			}
		}
	}
	for _, ref := range slices.Sorted(maps.Keys(staging)) {
		if _, err = r.repo.Run(nil, "update-ref", "-d", ref); err != nil {
			return err
		}
	}
	return nil
}
