package main

import (
	"maps"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
	multi "github.com/hrhgit/aigit/aigit-pro/aigit-multi-kit"
)

// 对端注销时直接关闭。活动单子上消失的改动，要等双方都见到落地和撤回。
func (p *peer) closeGone() error {
	m := p.sheet.Active
	var gone []string
	for _, id := range slices.Sorted(maps.Keys(p.open)) {
		if p.open[id].Dir.Owner(p.local) != p.machine {
			continue
		}
		if m != nil {
			if _, exists := m.Offer.Changes[id]; exists {
				continue
			}
		}
		gone = append(gone, id)
	}
	if len(gone) == 0 {
		return nil
	}
	if m == nil {
		for _, id := range gone {
			if err := p.close(id, "closed"); err != nil {
				return err
			}
		}
		return nil
	}
	if m.Synced != nil {
		ready, err := p.reachable(*m.Synced, p.main)
		if err != nil {
			return err
		}
		if !ready {
			p.waiting = true
			return nil
		}
	}
	evidence, err := p.closeEvidence(m, gone)
	if err != nil {
		return err
	}
	for _, id := range gone {
		if evidence[id].waiting {
			p.waiting = true
			continue
		}
		reason := "closed"
		if evidence[id].landed {
			reason = "landed"
		}
		if err = p.close(id, reason); err != nil {
			return err
		}
	}
	return nil
}

type closure struct {
	landed  bool
	waiting bool
}

// landing_count 只计本机收过版本的落地，landed 只列保留期内的版本。
// 两边都没列，或本机可能已经撤回了对方还没看到的落地，才需要查提交。
func (p *peer) closeEvidence(m *multi.Manifest, gone []string) (map[string]*closure, error) {
	evidence := make(map[string]*closure, len(gone))
	for _, id := range gone {
		evidence[id] = &closure{landed: p.open[id].LandingCount > 0}
	}
	for _, sha := range slices.Sorted(maps.Keys(m.Offer.Landed)) {
		cause := evidence[m.Offer.Landed[sha].Change]
		if cause == nil || cause.waiting {
			continue
		}
		seen, err := p.reachable(sha, p.main)
		if err != nil {
			return nil, err
		}
		cause.landed = true
		cause.waiting = !seen
	}
	sameTip := m.Synced != nil && *m.Synced == p.main
	var check []string
	needLive := false
	for _, id := range gone {
		c := evidence[id]
		if c.waiting || (c.landed && sameTip) {
			continue
		}
		check = append(check, id)
		needLive = needLive || !c.landed
	}
	if len(check) == 0 {
		return evidence, nil
	}
	// 先只查对方还没看到的区间。已经知道关闭原因且没有新撤回时，
	// 即使本机主干更靠前，也不需要再翻之前的提交。
	h := closeHistory{landings: map[string]string{}, reverts: map[string]bool{}}
	if !sameTip {
		span := p.main
		if m.Synced != nil {
			span = *m.Synced + ".." + p.main
		}
		if err := h.read(p.repo, span, check, true); err != nil {
			return nil, err
		}
	}
	if m.Synced != nil && (needLive || len(h.reverts) > 0) {
		if err := h.read(p.repo, *m.Synced, check, false); err != nil {
			return nil, err
		}
	}
	for sha, id := range h.landings {
		unseen, undone := h.reverts[sha]
		evidence[id].waiting = evidence[id].waiting || unseen
		evidence[id].landed = evidence[id].landed || !undone
	}
	return evidence, nil
}

type closeHistory struct {
	landings map[string]string // 落地提交 -> 改动号
	reverts  map[string]bool   // 被撤的落地提交 -> 是否有对方未见的撤回
}

// 按区间合批查，保留合并带来的侧枝。撤回和它指向的落地按提交号配对，
// 不能依赖 git log 返回它们的先后，也不能用版本号抵消别笔落地。
func (h *closeHistory) read(repo *kit.Git, span string, ids []string, unseen bool) error {
	args := []string{"log", "-z", "--format=%H%n%B", "--fixed-strings", "--grep=Aigit-Revert: "}
	wanted := make(map[string]bool, len(ids))
	for _, id := range ids {
		wanted[id] = true
		args = append(args, "--grep=Aigit-Change: "+id)
	}
	data, err := repo.Run(nil, append(args, span)...)
	if err != nil {
		return err
	}
	for entry := range strings.SplitSeq(string(data), "\x00") {
		sha, body, ok := strings.Cut(entry, "\n")
		if !ok {
			continue
		}
		id, targets := trunkTrailers(body)
		if wanted[id] {
			h.landings[sha] = id
		}
		for _, target := range targets {
			h.reverts[target] = h.reverts[target] || unseen
		}
	}
	return nil
}

// 与内核 CommitTrailers 一致，空值和混写的尾注都不算落地或撤回。
func trunkTrailers(body string) (string, []string) {
	changes := kit.Trailers(body, "Aigit-Change")
	versions := kit.Trailers(body, "Aigit-Version")
	reverts := kit.Trailers(body, "Aigit-Revert")
	rollbacks := kit.Trailers(body, "Aigit-Rollback")
	upto := kit.Trailers(body, "Aigit-Rollback-Upto")
	for _, items := range [][]string{changes, versions, reverts, rollbacks, upto} {
		if slices.Contains(items, "") {
			return "", nil
		}
	}
	if len(changes) > 0 || len(versions) > 0 {
		if len(changes) > 0 && len(versions) > 0 && len(reverts)+len(rollbacks)+len(upto) == 0 {
			return changes[len(changes)-1], nil
		}
		return "", nil
	}
	if len(upto) > 0 && len(rollbacks) == 0 {
		return "", nil
	}
	return "", reverts
}

func (p *peer) close(id, reason string) error {
	refusal, err := p.center.Answer(map[string]any{
		"op": "close", "change": id, "reason": reason,
		"expect": map[string]any{"queued": false},
	}, nil)
	if err != nil {
		return err
	}
	if refusal != nil {
		p.retry = true
		if refusal.Code != "changed" {
			p.problem("机器 %s：关闭改动 %s 失败：%s", short(p.machine), short(id), refusal.Message)
		}
		return nil
	}
	p.out.Closed = append(p.out.Closed, id)
	return p.dropStaging(id, "")
}
