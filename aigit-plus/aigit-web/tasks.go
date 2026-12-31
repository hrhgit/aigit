package main

import (
	"cmp"
	"slices"
	"strings"
)

func clipCard(value any) any {
	switch v := value.(type) {
	case string:
		return clip(v, 1000)
	case object:
		out := object{}
		for k, item := range v {
			out[k] = clipCard(item)
		}
		return out
	case []any:
		out := make([]any, len(v))
		for i, item := range v {
			out[i] = clipCard(item)
		}
		return out
	case []object:
		out := make([]object, len(v))
		for i, item := range v {
			out[i] = obj(clipCard(item))
		}
		return out
	case []string:
		out := make([]string, len(v))
		for i, item := range v {
			out[i] = clip(item, 1000)
		}
		return out
	}
	return value
}

func active(state any) bool { return state == "active" || state == "waiting" || state == "paused" }

func activeFirst(a, b bool) int {
	if a == b {
		return 0
	}
	if a {
		return -1
	}
	return 1
}

func firstTime(values ...any) int64 {
	for _, v := range values {
		if n, ok := integer(v); ok {
			return n
		}
	}
	return 0
}

type cardItem struct {
	card        object
	machine, id string
	lane        *lane
	start       int64
	turns       []object
}

func (it *cardItem) overlaps(start, stop int64) bool {
	end, ok := integer(it.card["end"])
	return it.start <= stop && (!ok || end >= start)
}

func (in *workInput) collectCards(lanes lanes, local string) []*cardItem {
	var items []*cardItem
	seen := map[string]bool{}
	byLane := map[*lane][]*cardItem{}
	for _, card := range in.cards {
		machine, ok := card["machine"].(string)
		if !ok {
			machine = local
		}
		l := lanes.match(machine, card)
		if l != nil {
			l.addCard(card)
		}
		id := str(card["id"])
		key := machine + "\x00" + id
		if id == "" || seen[key] {
			continue
		}
		seen[key] = true
		start := number(card["start"])
		if start <= 0 {
			start = number(card["published"])
		}
		last := firstTime(card["last"], card["end"], start)
		if start <= 0 || !active(card["state"]) && max(last, start) < in.since {
			continue
		}
		it := &cardItem{card: card, id: id, machine: machine, lane: l, start: start}
		items = append(items, it)
		if l != nil {
			byLane[l] = append(byLane[l], it)
		}
	}
	for l, group := range byLane {
		slices.SortFunc(group, func(a, b *cardItem) int { return cmp.Or(cmp.Compare(b.start, a.start), cmp.Compare(b.id, a.id)) })
		for i, t := range l.turns {
			start, ok := integer(t["start"])
			if !ok {
				continue
			}
			stop, ok := integer(t["end"])
			if !ok {
				if t["state"] == "running" {
					stop = in.now
				} else {
					stop = firstTime(t["last_seen"], start)
					if i+1 < len(l.turns) {
						stop = min(stop, firstTime(l.turns[i+1]["start"], stop))
					}
				}
			}
			for _, it := range group {
				if it.overlaps(start, max(stop, start)) {
					it.turns = append(it.turns, t)
					l.claimed[i] = true
					break
				}
			}
		}
	}
	return items
}

type claims struct{ changes, commits map[string]bool }

func taskFields(card object) object {
	row := selectFields(card, "id", "goal", "state", "reason", "wait", "dir", "end", "published", "minutes", "done_when", "plan", "follows", "to", "model", "effort", "on", "order", "result", "result_from", "replaced_by")
	for _, key := range []string{"bounds", "alters", "tests", "after", "lessons", "files", "left"} {
		list, _ := card[key].([]any)
		row[key] = list
	}
	return row
}

func actualFiles(row object, declared []string, total int64, conflict []string, landings []object) {
	set := map[string]bool{}
	for _, f := range declared {
		set[f] = true
	}
	for _, f := range conflict {
		set[f] = true
	}
	for _, l := range landings {
		for _, f := range stringsOf(l["files"]) {
			set[f] = true
		}
	}
	actual := sortedKeys(set)
	row["actual"], row["actual_total"] = actual[:min(len(actual), maxFiles)], max(total, int64(len(actual)))
	row["conflict"], row["landings"] = conflict, landings
}

func (in *workInput) cardTask(it *cardItem, commits map[string]object, claimed claims) object {
	card := it.card
	byCommit := map[string]object{}
	for _, id := range stringsOf(card["landed"]) {
		claimed.commits[id] = true
		byCommit[id] = commits[id]
		if byCommit[id] == nil {
			byCommit[id] = in.landingRow(landing{commit: id, at: firstTime(card["end"], it.start)}, &change{})
		}
	}
	last := max(it.start, number(card["last"]), number(card["end"]))
	for _, t := range it.turns {
		last = max(last, firstTime(t["end"], t["last_seen"], t["start"]))
		for _, l := range rows(t["landings"]) {
			id := str(l["commit"])
			claimed.commits[id] = true
			if byCommit[id] == nil {
				byCommit[id] = l
			}
		}
	}
	var landings, changes []object
	for _, id := range sortedKeys(byCommit) {
		l := byCommit[id]
		landings = append(landings, l)
		last = max(last, number(l["time"]))
	}
	slices.SortStableFunc(landings, byTime("time"))
	seen, conflicts := map[string]bool{}, map[string]bool{}
	add := func(c object) {
		id := str(c["change"])
		if seen[id] {
			return
		}
		seen[id], claimed.changes[id] = true, true
		changes = append(changes, c)
		for _, file := range stringsOf(c["conflict"]) {
			conflicts[file] = true
		}
	}
	for _, id := range stringsOf(card["pending"]) {
		claimed.changes[id] = true
		if c := in.changes[id]; c != nil {
			add(c.row(id))
		}
	}
	var address string
	if it.lane != nil {
		address = it.lane.agent
		for _, c := range it.lane.changes {
			if it.overlaps(number(c["start"]), number(c["end"])) {
				add(c)
			}
		}
	}
	agent, session, _ := strings.Cut(cmp.Or(str(card["agent"]), address), "/")
	if agent == "" {
		agent = str(card["to"])
	}
	row := taskFields(card)
	row["auto"], row["machine"], row["agent"], row["session"] = card["auto"] == true, it.machine, agent, session
	row["start"], row["last"], row["turns"], row["changes"] = it.start, last, it.turns, changes
	for _, k := range []string{"waiting_for", "confirmed", "live_landings"} {
		row[k] = card[k]
	}
	actualFiles(row, stringsOf(card["actual"]), number(card["actual_total"]), sortedKeys(conflicts), landings)
	return obj(clipCard(row))
}

func (in *workInput) unclaimed(id, local string, lanes lanes, claimed claims) object {
	c := in.changes[id]
	if claimed.changes[id] || !c.open && (len(c.landings) == 0 || c.last < in.since) {
		return nil
	}
	var landings, turns, changes []object
	for _, l := range c.landings {
		if !claimed.commits[l.commit] {
			landings = append(landings, in.landingRow(l, c))
		}
	}
	if len(c.landings) > 0 && len(landings) == 0 {
		return nil
	}
	slices.SortStableFunc(landings, byTime("time"))
	machine := cmp.Or(c.machine, local)
	agent, session, _ := strings.Cut(c.agent, "/")
	l := lanes[machine+"\x00"+c.agent]
	row := taskFields(nil)
	var goal string
	if l != nil {
		row["dir"] = l.dir
		if i, t := l.turnAt(c.made()); t != nil && !l.claimed[i] {
			turns = append(turns, t)
			goal = strings.TrimSpace(strings.SplitN(strings.TrimSpace(str(t["text"])), "\n", 2)[0])
		}
	}
	if goal == "" && len(landings) > 0 {
		goal = str(landings[0]["subject"])
	}
	row["id"], row["auto"], row["goal"] = "chg-"+clip(id, 8), true, cmp.Or(goal, c.title, "未建卡改动")
	row["machine"], row["agent"], row["session"] = machine, agent, session
	if c.open {
		row["state"] = "active"
		changes = append(changes, c.row(id))
	} else {
		row["state"], row["reason"], row["end"] = "closed", "done", c.last
	}
	row["start"], row["last"], row["turns"], row["changes"] = c.start, c.last, turns, changes
	actualFiles(row, nil, 0, c.conflict, landings)
	return obj(clipCard(row))
}

func (in *workInput) tasks(lanes lanes, local string, ids []string, commits map[string]object) []object {
	claimed := claims{map[string]bool{}, map[string]bool{}}
	var tasks []object
	for _, it := range in.collectCards(lanes, local) {
		tasks = append(tasks, in.cardTask(it, commits, claimed))
	}
	for _, id := range ids {
		if row := in.unclaimed(id, local, lanes, claimed); row != nil {
			tasks = append(tasks, row)
		}
	}
	slices.SortStableFunc(tasks, func(a, b object) int {
		return cmp.Or(activeFirst(active(a["state"]), active(b["state"])), byTime("last")(b, a), byTime("start")(b, a), cmp.Compare(str(a["id"]), str(b["id"])))
	})
	return tasks
}
