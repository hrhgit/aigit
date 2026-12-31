package main

import (
	"fmt"
	"math"
	"slices"
	"sort"
)

type owners struct {
	sessions, dirs   map[string][]*card
	closes, sameTurn map[*card]int64
}

func (h *history) owners(items []*card) owners {
	o := owners{map[string][]*card{}, map[string][]*card{}, map[*card]int64{}, map[*card]int64{}}
	for _, c := range items {
		if c.ephemeral || c.machine != nil || c.On != nil {
			continue
		}
		if c.Dir != "" {
			o.dirs[c.Dir] = append(o.dirs[c.Dir], c)
		}
		if c.Agent != nil {
			o.sessions[*c.Agent] = append(o.sessions[*c.Agent], c)
		}
		o.closes[c] = math.MaxInt64
		if c.End == nil {
			continue
		}
		o.closes[c] = *c.End
		turns := h.bySession[value(h.worker(c))]
		pos := sort.Search(len(turns), func(i int) bool { return turns[i].Start > *c.End })
		if pos == 0 {
			continue
		}
		end := int64(math.MaxInt64)
		if pos < len(turns) {
			end = turns[pos].Start - 1
		}
		o.closes[c] = end
		if c.Reason == done {
			if until := turns[pos-1].until; until != nil {
				end = min(end, *until)
			}
			o.sameTurn[c] = end
		}
	}
	return o
}

// 游标比较同一中心内的开卡顺序。同秒的版本用提交号判断是在界线前还是后。
type versionBoundary struct {
	Event int64    `json:"event"`
	Seen  []string `json:"seen"`
}

func (s *snapshot) boundary(c *card, at int64) *versionBoundary {
	b := &versionBoundary{Event: s.Last}
	for _, ch := range s.Changes {
		inDir := ch.path() == c.Dir
		if !inDir && c.Agent == nil {
			continue
		}
		for _, v := range ch.Versions {
			if v.Created == at && (inDir || c.Agent != nil && equal(v.Who.Agent, c.Agent)) {
				b.Seen = append(b.Seen, v.Commit)
			}
		}
	}
	return b
}

func (c *card) started(v version) bool {
	return c.Start < v.Created || c.Start == v.Created && (c.OpenedAt == nil || !slices.Contains(c.OpenedAt.Seen, v.Commit))
}

func (c *card) openAt(v version) bool {
	return c.started(v) && (c.End == nil || v.Created < *c.End ||
		v.Created == *c.End && (c.ClosedAt == nil || slices.Contains(c.ClosedAt.Seen, v.Commit)))
}

func newer(a, b *card) bool {
	if b == nil || a.Start != b.Start {
		return b == nil || a.Start > b.Start
	}
	if a.OpenedAt != nil && b.OpenedAt != nil && a.OpenedAt.Event != b.OpenedAt.Event {
		return a.OpenedAt.Event > b.OpenedAt.Event
	}
	if (a.End == nil) != (b.End == nil) {
		return a.End == nil
	}
	if a.awaiting() != b.awaiting() {
		return !a.awaiting()
	}
	return value(a.End) >= value(b.End)
}

func unique(items []*card, matches func(*card) bool) (*card, bool) {
	var found *card
	for _, c := range items {
		if matches(c) {
			if found != nil {
				return nil, true
			}
			found = c
		}
	}
	return found, false
}

// 第二个返回值表示多个候选。只有完全无人认领的版本才能按会话生成临时卡。
func (o owners) attribute(v version, dir string) (*card, bool) {
	at := v.Created
	items := o.dirs[dir]
	matches := func(c *card) bool {
		return at <= o.closes[c] && (c.openAt(v) || c.started(v) && c.End != nil && o.closes[c] > *c.End)
	}
	if v.Who.Agent != nil {
		var best *card
		for _, c := range o.sessions[*v.Who.Agent] {
			if matches(c) && newer(c, best) {
				best = c
			}
		}
		if best != nil {
			return best, false
		}
		return unique(items, func(c *card) bool {
			return c.Agent == nil && matches(c)
		})
	}
	open := func(c *card) bool { return c.openAt(v) }
	if c, many := unique(items, open); many {
		found, _ := unique(items, func(c *card) bool {
			return open(c) && (c.ClosedAt != nil || !equal(c.End, &at)) && !c.awaiting()
		})
		return found, found == nil
	} else if c != nil {
		return c, false
	}
	return unique(items, func(c *card) bool {
		end, ok := o.sameTurn[c]
		return c.started(v) && !c.openAt(v) && ok && at <= end
	})
}

func (h *history) automatic(v version, dir string, seen map[*turn]*card, cs *cards) *card {
	var chosen *turn
	if v.Who.Agent != nil {
		for _, t := range slices.Backward(h.bySession[*v.Who.Agent]) {
			if t.matches(v.Created) {
				chosen = t
				break
			}
		}
	} else {
		for _, t := range h.byDir[dir] {
			if t.matches(v.Created) {
				if chosen != nil {
					return nil
				}
				chosen = t
			}
		}
	}
	if chosen == nil {
		return nil
	}
	if c := seen[chosen]; c != nil {
		return c
	}
	ordinal := 0
	for _, t := range h.bySession[chosen.identity()] {
		if t == chosen {
			break
		}
		if t.Start == chosen.Start {
			ordinal++
		}
	}
	id := digest([]byte(fmt.Sprintf("%s/%d/%d", chosen.identity(), chosen.Start, ordinal)))[:8]
	c := newCard(id, plan{Goal: chosen.Text}, ptr(chosen.identity()), chosen.Dir, v.Base, chosen.Start)
	c.Auto = true
	c.ephemeral = true
	c.turns = []*turn{chosen}
	if !chosen.open() {
		c.State, c.Reason = closed, done
		c.End = chosen.until
	}
	cs.items = append(cs.items, c)
	seen[chosen] = c
	return c
}
