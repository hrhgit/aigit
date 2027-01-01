package webkit

import (
	"cmp"
	"slices"
	"strings"
)

func clipCard(value any) any {
	switch v := value.(type) {
	case string:
		return Clip(v, 1000)
	case Object:
		out := Object{}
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
	case []Object:
		out := make([]Object, len(v))
		for i, item := range v {
			out[i] = Obj(clipCard(item))
		}
		return out
	case []string:
		out := make([]string, len(v))
		for i, item := range v {
			out[i] = Clip(item, 1000)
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
		if n, ok := Integer(v); ok {
			return n
		}
	}
	return 0
}

type cardItem struct {
	card        Object
	machine, id string
	lane        *lane
	start       int64
	turns       []Object
}

func (it *cardItem) overlaps(start, stop int64) bool {
	end, ok := Integer(it.card["end"])
	return it.start <= stop && (!ok || end >= start)
}

func (in *WorkInput) collectCards(lanes lanes, local string) []*cardItem {
	var items []*cardItem
	seen := map[string]bool{}
	byLane := map[*lane][]*cardItem{}
	for _, card := range in.Cards {
		if card == nil {
			continue
		}
		machine, ok := card["machine"].(string)
		if !ok {
			machine = local
		}
		l := lanes.match(machine, card)
		if l != nil {
			l.addCard(card)
		}
		id := Str(card["id"])
		key := machine + "\x00" + id
		if id == "" || seen[key] {
			continue
		}
		seen[key] = true
		start := Number(card["start"])
		if start <= 0 {
			start = Number(card["published"])
		}
		last := firstTime(card["last"], card["end"], start)
		if start <= 0 || !active(card["state"]) && max(last, start) < in.Since {
			continue
		}
		it := &cardItem{card: card, id: id, machine: machine, lane: l, start: start, turns: []Object{}}
		items = append(items, it)
		if l != nil {
			byLane[l] = append(byLane[l], it)
		}
	}
	for l, group := range byLane {
		slices.SortFunc(group, func(a, b *cardItem) int { return cmp.Or(cmp.Compare(b.start, a.start), cmp.Compare(b.id, a.id)) })
		for i, t := range l.turns {
			start, ok := Integer(t["start"])
			if !ok {
				continue
			}
			stop, ok := Integer(t["end"])
			if !ok {
				if t["state"] == "running" {
					stop = in.Now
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

func taskFields(card Object) Object {
	row := SelectFields(card, "id", "goal", "state", "reason", "wait", "dir", "end", "published", "minutes", "done_when", "plan", "follows", "to", "model", "effort", "on", "order", "result", "result_from", "replaced_by")
	for _, key := range []string{"bounds", "alters", "tests", "after", "lessons", "files", "left"} {
		switch list := card[key].(type) {
		case []any:
			row[key] = list
		case []string:
			row[key] = list
		default:
			row[key] = []any{}
		}
	}
	if title := Str(card["title"]); title != "" {
		row["title"] = title
	}
	if parts, ok := card["parts"].([]any); ok {
		row["parts"] = parts
	}
	return row
}

func actualFiles(row Object, declared []string, total int64, conflict []string, landings []Object) {
	set := map[string]bool{}
	for _, f := range declared {
		set[f] = true
	}
	for _, f := range conflict {
		set[f] = true
	}
	for _, l := range landings {
		for _, f := range StringsOf(l["files"]) {
			set[f] = true
		}
	}
	actual := SortedKeys(set)
	if actual == nil {
		actual = []string{}
	}
	if conflict == nil {
		conflict = []string{}
	}
	row["actual"], row["actual_total"] = actual[:min(len(actual), MaxFiles)], max(total, int64(len(actual)))
	row["conflict"], row["landings"] = conflict, landings
}

func (in *WorkInput) cardTask(it *cardItem, commits map[string]Object, claimed claims) Object {
	card := it.card
	byCommit := map[string]Object{}
	for _, id := range StringsOf(card["landed"]) {
		claimed.commits[id] = true
		byCommit[id] = commits[id]
		if byCommit[id] == nil {
			byCommit[id] = in.landingRow(Landing{Commit: id, At: firstTime(card["end"], it.start)}, &Change{})
		}
	}
	last := max(it.start, Number(card["last"]), Number(card["end"]))
	for _, t := range it.turns {
		last = max(last, firstTime(t["end"], t["last_seen"], t["start"]))
		for _, l := range Rows(t["landings"]) {
			id := Str(l["commit"])
			claimed.commits[id] = true
			if byCommit[id] == nil {
				byCommit[id] = l
			}
		}
	}
	landings, changes := []Object{}, []Object{}
	for _, id := range SortedKeys(byCommit) {
		l := byCommit[id]
		landings = append(landings, l)
		last = max(last, Number(l["time"]))
	}
	slices.SortStableFunc(landings, ByTime("time"))
	seen, conflicts := map[string]bool{}, map[string]bool{}
	add := func(c Object) {
		id := Str(c["change"])
		if seen[id] {
			return
		}
		seen[id], claimed.changes[id] = true, true
		changes = append(changes, c)
		for _, file := range StringsOf(c["conflict"]) {
			conflicts[file] = true
		}
	}
	for _, id := range StringsOf(card["pending"]) {
		claimed.changes[id] = true
		if c := in.Changes[id]; c != nil {
			add(c.row(id))
		}
	}
	var address string
	if it.lane != nil {
		address = it.lane.agent
		for _, c := range it.lane.changes {
			if it.overlaps(Number(c["start"]), Number(c["end"])) {
				add(c)
			}
		}
	}
	agent, session, _ := strings.Cut(cmp.Or(Str(card["agent"]), address), "/")
	if agent == "" {
		agent = Str(card["to"])
	}
	row := taskFields(card)
	row["auto"], row["machine"], row["agent"], row["session"] = card["auto"] == true, it.machine, agent, session
	row["start"], row["last"], row["turns"], row["changes"] = it.start, last, it.turns, changes
	for _, k := range []string{"waiting_for", "confirmed", "live_landings"} {
		row[k] = card[k]
	}
	actualFiles(row, StringsOf(card["actual"]), Number(card["actual_total"]), SortedKeys(conflicts), landings)
	return Obj(clipCard(row))
}

func (in *WorkInput) unclaimed(id, local string, lanes lanes, claimed claims) Object {
	c := in.Changes[id]
	if claimed.changes[id] || !c.Open && (len(c.Landings) == 0 || c.Last < in.Since) {
		return nil
	}
	landings, turns, changes := []Object{}, []Object{}, []Object{}
	for _, l := range c.Landings {
		if !claimed.commits[l.Commit] {
			landings = append(landings, in.landingRow(l, c))
		}
	}
	if len(c.Landings) > 0 && len(landings) == 0 {
		return nil
	}
	slices.SortStableFunc(landings, ByTime("time"))
	machine := c.machineID(local)
	agent, session, _ := strings.Cut(c.Agent, "/")
	l := lanes[machine+"\x00"+c.Agent]
	row := taskFields(nil)
	var goal string
	if l != nil {
		row["dir"] = l.dir
		if i, t := l.turnAt(c.made()); t != nil && !l.claimed[i] {
			turns = append(turns, t)
			goal = strings.TrimSpace(strings.SplitN(strings.TrimSpace(Str(t["text"])), "\n", 2)[0])
		}
	}
	if goal == "" && len(landings) > 0 {
		goal = Str(landings[0]["subject"])
	}
	row["id"], row["auto"], row["goal"] = "chg-"+Clip(id, 8), true, cmp.Or(goal, c.Title, "未建卡改动")
	row["machine"], row["agent"], row["session"] = machine, agent, session
	if c.Open {
		row["state"] = "active"
		changes = append(changes, c.row(id))
	} else {
		row["state"], row["reason"], row["end"] = "closed", "done", c.Last
	}
	row["start"], row["last"], row["turns"], row["changes"] = c.Start, c.Last, turns, changes
	actualFiles(row, nil, 0, c.Conflict, landings)
	return Obj(clipCard(row))
}

func (in *WorkInput) tasks(lanes lanes, local string, ids []string, commits map[string]Object) []Object {
	claimed := claims{map[string]bool{}, map[string]bool{}}
	tasks := []Object{}
	for _, it := range in.collectCards(lanes, local) {
		tasks = append(tasks, in.cardTask(it, commits, claimed))
	}
	for _, id := range ids {
		if row := in.unclaimed(id, local, lanes, claimed); row != nil {
			tasks = append(tasks, row)
		}
	}
	slices.SortStableFunc(tasks, func(a, b Object) int {
		return cmp.Or(activeFirst(active(a["state"]), active(b["state"])), ByTime("last")(b, a), ByTime("start")(b, a), cmp.Compare(Str(a["id"]), Str(b["id"])))
	})
	return tasks
}
