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
	history, err := multi.Changes(p.center, gone, "landings")
	if err != nil {
		return err
	}
	reverts := map[string][]string{}
	for _, c := range history {
		for _, l := range c.Landings {
			if l.Reverted != nil {
				reverts[c.ID] = append(reverts[c.ID], *l.Reverted)
			}
		}
	}
	reverted, err := p.revertedSince(m)
	if err != nil {
		return err
	}
	landings := map[string][]string{}
	for _, sha := range slices.Sorted(maps.Keys(m.Offer.Landed)) {
		change := m.Offer.Landed[sha].Change
		landings[change] = append(landings[change], sha)
	}
	var ready []string
	for _, id := range gone {
		seen, err := p.bothSeen(m, landings[id], reverts[id], reverted)
		if err != nil {
			return err
		}
		if !seen {
			p.waiting = true
			continue
		}
		ready = append(ready, id)
	}
	for _, id := range ready {
		reason := "closed"
		if p.open[id].LandingCount > 0 || len(landings[id]) > 0 {
			reason = "landed"
		}
		if err = p.close(id, reason); err != nil {
			return err
		}
	}
	return nil
}

func (p *peer) revertedSince(m *multi.Manifest) (map[string]bool, error) {
	if m.Synced == nil || *m.Synced == p.main || len(m.Offer.Landed) == 0 {
		return nil, nil
	}
	history, err := p.repo.Run(nil, "log", "--format=%B%x1e", *m.Synced+".."+p.main)
	if err != nil {
		return nil, err
	}
	reverted := map[string]bool{}
	for msg := range strings.SplitSeq(string(history), "\x1e") {
		for _, sha := range kit.Trailers(msg, "Aigit-Revert") {
			if sha != "" {
				reverted[sha] = true
			}
		}
	}
	return reverted, nil
}

func (p *peer) bothSeen(m *multi.Manifest, landings, reverts []string, reverted map[string]bool) (bool, error) {
	for _, sha := range landings {
		if seen, err := p.reachable(sha, p.main); err != nil || !seen {
			return false, err
		}
		if reverted[sha] {
			return false, nil
		}
	}
	for _, rev := range reverts {
		if m.Synced == nil {
			return false, nil
		}
		if *m.Synced != p.main {
			if seen, err := p.reachable(rev, *m.Synced); err != nil || !seen {
				return false, err
			}
		}
	}
	return true, nil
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
