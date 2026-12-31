package main

import (
	"fmt"
	"maps"
	"slices"
	"strings"
	"sync"
	"time"
)

type landing struct {
	commit, agent string
	at, made      int64
}

type change struct {
	title, machine, agent string
	start, last           int64
	open                  bool
	conflict              []string
	conflicts, rejected   int
	versions              map[string]int64
	landings              []landing
}

type history struct {
	seq     int64
	changes map[string]*change
}

func (log *history) apply(event object) {
	log.seq = max(log.seq, number(event["seq"]))
	id, kind := str(event["change"]), str(event["kind"])
	at, ok := integer(event["time"])
	if id == "" || kind == "" || !ok {
		return
	}
	d := obj(event["data"])
	who := obj(d["who"])
	c := log.changes[id]
	if c == nil {
		c = &change{start: at, last: at, open: true, versions: map[string]int64{}}
		log.changes[id] = c
	}
	if kind == "opened" || kind == "version" || kind == "landed" {
		if agent := str(who["agent"]); agent != "" {
			c.agent = agent
		}
		if machine := str(who["machine_id"]); machine != "" {
			c.machine = machine
		}
	}
	switch kind {
	case "opened":
		c.title = str(d["title"])
	case "version":
		if version := str(d["version"]); version != "" {
			c.versions[version] = at
		}
	case "conflict_found":
		c.conflicts++
		if d["with"] == nil {
			c.conflict = stringsOf(d["paths"])
		}
		return
	case "conflict_cleared":
		if d["with"] == nil {
			c.conflict = nil
		}
		return
	case "rejected":
		c.rejected++
	case "landed":
		if commit := str(d["main"]); commit != "" {
			made, found := c.versions[str(d["version"])]
			if !found {
				made = at
			}
			c.landings = append(c.landings, landing{commit, c.agent, at, made})
		}
	case "closed":
		c.open = false
	}
	c.last = max(c.last, at)
}

func (log *history) read(s source, from int64, events []object) error {
	if log.seq < from {
		if err := s.visitEvents(log.seq, &from, log.apply); err != nil {
			log.seq = 0
			clear(log.changes)
			return err
		}
	}
	for _, e := range events {
		log.apply(e)
	}
	return nil
}

func (log *history) forgetBefore(since int64) {
	maps.DeleteFunc(log.changes, func(_ string, c *change) bool { return !c.open && c.last < since })
}

type revisionRows struct {
	revision string
	value    []object
}

func (list *revisionRows) load(s source, available bool, key string, args ...string) error {
	if !available {
		*list = revisionRows{}
		return nil
	}
	if list.revision != "" {
		args = append(args, "--if-revision", list.revision)
	}
	r := s.query("", args...)
	if r.value["unchanged"] == true && list.revision != "" {
		return nil
	}
	if _, ok := r.value[key].([]any); !ok {
		list.revision = ""
		if key != "cards" {
			list.value = nil
		}
		if r.err != nil {
			return r.err
		}
		return fmt.Errorf("回答缺少 %s", key)
	}
	list.revision = str(r.value["revision"])
	list.value = rows(r.value[key])
	return nil
}

type workCache struct {
	history
	turns, cards, reported revisionRows
	since                  int64
	titles                 []object
	titlesAt               time.Time
	commits, distance      map[string]object
}

func newWorkCache() workCache {
	return workCache{history: history{changes: map[string]*change{}}, commits: map[string]object{}}
}

func (s source) workSnapshot(cache *workCache, r *raw, state object, now, from int64, events []object) object {
	since := (now/86400 - 14) * 86400
	if cache.since != since {
		cache.turns.revision = ""
		cache.since = since
	}
	locator := s.git.Plugins()
	hasAgent := r.plugins["agent"].value != nil
	var group sync.WaitGroup
	var errs [4]error
	group.Go(func() { errs[0] = cache.turns.load(s, hasAgent, "turns", "agent", "turns", "--since", decimal(since)) })
	group.Go(func() {
		errs[1] = cache.reported.load(s, locator.Find("message") != "", "machines", "message", "turns", "--skip-local-turns")
	})
	group.Go(func() {
		errs[2] = cache.cards.load(s, locator.Find("card") != "", "cards", "card", "ls", "--all", "--summary")
	})
	group.Go(func() { errs[3] = cache.read(s, from, events) })
	if time.Since(cache.titlesAt) >= time.Minute {
		if !hasAgent {
			cache.titles = nil
		} else if res := s.query("", "agent", "sessions"); res.err == nil {
			cache.titles = rows(res.value["sessions"])
			cache.titlesAt = time.Now()
		}
	}
	group.Wait()
	var errors []object
	for i, what := range []string{"agent turns", "message turns", "card ls", "events"} {
		if errs[i] != nil {
			errors = append(errors, failure(what, errs[i]))
		}
	}
	cache.forgetBefore(since)
	multi := r.plugins["multi"].value
	shared := str(obj(multi["trunk"])["shared"])
	in := workInput{
		now: now, since: since, repo: state["repo"], decisions: state["decisions"],
		errors: append(errors, rows(state["errors"])...), local: r.machine,
		turns: cache.turns.value, titles: cache.titles, cards: cache.cards.value,
		reported: cache.reported.value, machines: rows(multi["machines"]),
		names: object{}, changes: cache.changes, commits: cache.commits, shared: shared,
	}
	// 工作记录按 local 的有无区分 web 和只读 site。web 缺本机号时仍显示总览入口。
	if in.local == nil {
		in.local = new(string)
	}
	for _, m := range rows(state["machines"]) {
		in.names[str(m["machine"])] = m["name"]
	}
	group.Go(func() { s.loadCommits(cache) })
	if shared != "" {
		group.Go(func() {
			if out, err := s.git.Run(nil, "rev-list", shared+".."+mainRef); err == nil {
				in.unshared = map[string]bool{}
				for _, id := range strings.Fields(string(out)) {
					in.unshared[id] = true
				}
			}
		})
		in.distance = s.measure(in.machines, shared, cache.distance)
	}
	cache.distance = in.distance
	group.Wait()
	return in.build()
}

func (s source) loadCommits(cache *workCache) {
	wanted := map[string]bool{}
	for _, c := range cache.changes {
		for _, l := range c.landings {
			wanted[l.commit] = true
		}
	}
	for _, card := range cache.cards.value {
		for _, id := range stringsOf(card["landed"]) {
			wanted[id] = true
		}
	}
	for id := range cache.commits {
		if !wanted[id] {
			delete(cache.commits, id)
		}
		delete(wanted, id)
	}
	for batch := range slices.Chunk(sortedKeys(wanted), 200) {
		args := []string{"log", "--no-walk=unsorted", "--ignore-missing", "--diff-merges=first-parent", "--name-only", "-z", "--format=%x1e%H%x1f%s%x1f"}
		out, err := s.git.Run(nil, append(args, batch...)...)
		if err != nil {
			continue
		}
		for rec := range strings.SplitSeq(string(out), "\x1e") {
			id, tail, _ := strings.Cut(rec, "\x1f")
			subject, paths, ok := strings.Cut(tail, "\x1f")
			if !ok {
				continue
			}
			var names []string
			total := 0
			for f := range strings.SplitSeq(paths, "\x00") {
				if name := strings.TrimLeft(f, "\n"); name != "" {
					if total < maxFiles {
						names = append(names, name)
					}
					total++
				}
			}
			cache.commits[id] = object{"subject": subject, "files": names, "files_total": total}
		}
	}
}

func (s source) measure(machines []object, shared string, known map[string]object) map[string]object {
	next := map[string]object{}
	for _, m := range machines {
		main := str(m["main"])
		key := main + "\x00" + shared
		if _, seen := next[key]; seen || main == "" {
			continue
		}
		next[key] = known[key]
		if next[key] != nil {
			continue
		}
		out, err := s.git.Run(nil, "rev-list", "--left-right", "--count", main+"..."+shared)
		if err != nil {
			continue
		}
		var ahead, behind uint64
		if _, err := fmt.Sscan(string(out), &ahead, &behind); err == nil {
			next[key] = object{"ahead": ahead, "behind": behind}
		}
	}
	return next
}
