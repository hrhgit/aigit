package main

import (
	"fmt"
	"maps"
	"strings"
	"sync"
	"time"

	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

type history struct {
	seq     int64
	changes map[string]*webkit.Change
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
		c = &webkit.Change{Start: at, Last: at, Open: true, Versions: map[string]int64{}}
		log.changes[id] = c
	}
	if kind == "opened" || kind == "version" || kind == "landed" {
		if agent := str(who["agent"]); agent != "" {
			c.Agent = agent
		}
		if machine := str(who["machine_id"]); machine != "" {
			c.Machine = &machine
		}
	}
	switch kind {
	case "opened":
		c.Title = str(d["title"])
	case "version":
		if version := str(d["version"]); version != "" {
			c.Versions[version] = at
		}
	case "conflict_found":
		c.Conflicts++
		if d["with"] == nil {
			c.Conflict = stringsOf(d["paths"])
		}
		return
	case "conflict_cleared":
		if d["with"] == nil {
			c.Conflict = nil
		}
		return
	case "rejected":
		c.Rejected++
	case "landed":
		if commit := str(d["main"]); commit != "" {
			made, found := c.Versions[str(d["version"])]
			if !found {
				made = at
			}
			c.Landings = append(c.Landings, webkit.Landing{Commit: commit, Agent: c.Agent, At: at, Made: made})
		}
	case "closed":
		c.Open = false
	}
	c.Last = max(c.Last, at)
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
	maps.DeleteFunc(log.changes, func(_ string, c *webkit.Change) bool { return !c.Open && c.Last < since })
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
	if key == "turns" {
		for _, row := range list.value {
			host, id, _ := strings.Cut(str(row["session"]), "/")
			row["agent"], row["session"] = host, id
			state := str(row["outcome"])
			if state == "normal" {
				state = "done"
			}
			row["state"] = state
		}
	}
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
	return workCache{history: history{changes: map[string]*webkit.Change{}}, commits: map[string]object{}}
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
			for _, row := range cache.titles {
				host, id, _ := strings.Cut(str(row["session"]), "/")
				row["agent"], row["session"] = host, id
			}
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
	in := webkit.WorkInput{
		Now: now, Since: since, Repo: state["repo"], Decisions: state["decisions"],
		Errors: append(errors, rows(state["errors"])...), Local: r.machine,
		Turns: cache.turns.value, Titles: cache.titles, Cards: cache.cards.value,
		Reported: cache.reported.value, Machines: rows(multi["machines"]),
		Names: object{}, Changes: cache.changes, Commits: cache.commits, Shared: shared,
	}
	// 工作记录按 Local 的有无区分 web 和只读 site。web 缺本机号时仍显示总览入口。
	if in.Local == nil {
		in.Local = new(string)
	}
	for _, m := range rows(state["machines"]) {
		in.Names[str(m["machine"])] = m["name"]
	}
	wanted := map[string]bool{}
	for _, c := range cache.changes {
		for _, l := range c.Landings {
			wanted[l.Commit] = true
		}
	}
	for _, card := range cache.cards.value {
		for _, id := range stringsOf(card["landed"]) {
			wanted[id] = true
		}
	}
	group.Go(func() { webkit.LoadCommits(s.git, cache.commits, wanted) })
	if shared != "" {
		group.Go(func() { in.Unshared = webkit.UnsharedCommits(s.git, shared, mainRef) })
		in.Distance = webkit.MeasureDistance(s.git, in.Machines, shared, cache.distance)
	}
	cache.distance = in.Distance
	group.Wait()
	return in.Build()
}
