package main

import (
	"slices"
)

type cards struct {
	mail          map[string]mail
	outgoing      outbox
	appendWorkers map[string]bool
	localMachine  *string
	lookedUp      bool
	*localCards
	collected bool
	trunk     *trunk
}

type opening struct {
	current *card
	since   int64
}

type batch struct {
	owner *card
	base  string
}

type missingWork struct {
	owner      *card
	version    version
	successors []string
}

func sortedUnique(values []string) []string {
	slices.Sort(values)
	return slices.Compact(values)
}

func addUnique(list []string, id string) []string {
	if !slices.Contains(list, id) {
		list = append(list, id)
	}
	return list
}

func (h *history) collect(cs *cards) error {
	if err := h.changes(cs, false, nil); err != nil {
		return err
	}
	for _, c := range cs.items {
		h.attachTurns(c)
	}
	return nil
}

func (h *history) changes(cs *cards, landingsOnly bool, start *opening) error {
	if start == nil {
		cs.items = slices.DeleteFunc(cs.items, func(c *card) bool { return c.ephemeral })
		for _, c := range cs.items {
			if c.machine == nil {
				c.actual = nil
				c.actualTotal = 0
				c.pending = nil
				c.landed = nil
				c.live = nil
				c.localDelivery = nil
				if c.On == nil {
					c.localDelivery = &delivery{}
				}
				c.last = c.Start
			}
		}
	}
	snap, err := h.snapshot()
	if err != nil {
		return err
	}
	if start == nil && snap.Main != nil && (cs.trunk == nil || !equal(cs.trunk.Main, snap.Main)) && slices.ContainsFunc(snap.Changes, func(ch change) bool { return len(ch.Landings) > 0 }) {
		cs.trunk, err = h.readTrunk(*snap.Main)
		if err != nil {
			return err
		}
	}
	checks := &landingChecks{history: h}
	defer checks.close()
	owners := h.owners(cs.items)
	batches := map[string]batch{}
	auto := map[*turn]*card{}
	var missing []missingWork
	for _, ch := range snap.Changes {
		// landings 已由中心按这条主干核对过。其他机器传来的提交仍需查 Git。
		if cs.trunk != nil && snap.Main != nil && equal(cs.trunk.Main, snap.Main) {
			for _, l := range ch.Landings {
				cs.trunk.onTrunk(l.MainCommit)
			}
		}
		latest := map[*card]int{}
		path := ch.path()
		for pos, v := range ch.Versions {
			if v.Who.Agent == nil && path == "" || start != nil && v.Created < min(start.current.Start, start.since) {
				continue
			}
			c, ambiguous := owners.attribute(v, path)
			if c == nil && !ambiguous && !landingsOnly && start == nil {
				c = h.automatic(v, path, auto, cs)
			}
			if c == nil || start != nil && c != start.current && (c.State != active || c.Start <= start.since) {
				continue
			}
			c.last = max(c.last, v.Created)
			if start == nil {
				latest[c] = pos
				for _, l := range ch.Landings {
					if l.Version != v.Commit {
						continue
					}
					c.localDelivery.add(l)
					c.landed = addUnique(c.landed, l.MainCommit)
					if l.Live && (cs.trunk == nil || !cs.trunk.parked[l.MainCommit]) {
						c.live = addUnique(c.live, l.MainCommit)
					}
				}
			}
			if !landingsOnly {
				batches[v.Commit] = batch{c, v.Base}
			}
		}
		for c, pos := range latest {
			if unresolved := checks.checkLatest(c, ch, pos); unresolved != nil {
				missing = append(missing, *unresolved)
			}
		}
	}
	for _, m := range missing {
		if !m.recovered(checks, cs.trunk) {
			m.owner.localDelivery = nil
		}
	}
	if !landingsOnly {
		if err := h.diff(cs, batches); err != nil {
			return err
		}
	}
	if start == nil {
		for _, c := range cs.items {
			if c.here() &&
				c.Reason == done &&
				c.Handoff != nil &&
				c.Handoff.Version != nil &&
				c.localDelivery != nil &&
				!c.localDelivery.covers(checks, c.Handoff, c.landed) &&
				!c.receivedLanding(checks, snap.Changes) {
				c.localDelivery = nil
			}
		}
		cs.collected = true
	}
	return nil
}

func (h *landingChecks) checkLatest(c *card, ch change, pos int) *missingWork {
	v := ch.Versions[pos]
	if slices.ContainsFunc(ch.Landings, func(l landedVersion) bool { return l.Version == v.Commit }) {
		return nil
	}
	var successors []string
	covered := false
	for _, l := range ch.Landings {
		if !slices.ContainsFunc(ch.Versions[pos+1:], func(s version) bool { return s.Commit == l.Version }) {
			continue
		}
		successors = append(successors, l.MainCommit)
		if h.inLanding(v.Base, v.Commit, l.MainCommit) {
			covered = true
			c.localDelivery.add(l)
		}
	}
	if !covered {
		if ch.State == "open" {
			c.pending = append(c.pending, ch.ID)
		} else if pos+1 < len(ch.Versions) && len(ch.Landings) > 0 {
			if c.To == nil {
				return &missingWork{c, v, successors}
			}
			c.localDelivery = nil
		}
	}
	return nil
}

func (m missingWork) recovered(r *landingChecks, t *trunk) bool {
	return len(m.successors) > 0 && slices.ContainsFunc(m.owner.landed, func(id string) bool {
		return !slices.ContainsFunc(m.successors, func(prior string) bool { return prior == id || !t.contains(r.repository, prior, id) }) &&
			r.inLanding(m.version.Base, m.version.Commit, id)
	})
}

func (h *history) diff(cs *cards, batches map[string]batch) error {
	type files struct {
		Base  string   `json:"base"`
		Names []string `json:"names"`
	}
	if len(batches) > 0 {
		cache := map[string]files{}
		if readJSON(h.cache("files"), &cache) != nil {
			cache = map[string]files{}
		}
		var missing [][2]string
		for commit, b := range batches {
			if f, ok := cache[commit]; ok && f.Base == b.base {
				b.owner.actual = append(b.owner.actual, f.Names...)
			} else {
				missing = append(missing, [2]string{commit, b.base})
			}
		}
		if len(missing) > 0 {
			lists, err := h.git.DiffNamesBatch(missing)
			if err != nil {
				return err
			}
			for i, v := range missing {
				c := batches[v[0]].owner
				c.actual = append(c.actual, lists[i]...)
				cache[v[0]] = files{v[1], lists[i]}
			}
			h.cacheValue("files", cache)
		}
	}
	for _, c := range cs.items {
		c.actual = sortedUnique(c.actual)
		if c.machine == nil {
			c.actualTotal = len(c.actual)
		}
	}
	return nil
}
