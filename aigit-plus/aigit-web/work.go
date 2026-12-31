package main

import (
	"cmp"
	"maps"
	"slices"
	"strings"
)

// 与 aigit-web-kit/ts/work/build.ts 共用样例。只整理传入的数据，不在这里发命令。
type workInput struct {
	now, since                               int64
	repo, decisions                          any
	errors                                   []object
	local                                    *string
	turns, titles, cards, reported, machines []object
	names                                    object
	shared                                   string
	changes                                  map[string]*change
	commits, distance                        map[string]object
	unshared                                 map[string]bool
}

type lane struct {
	machine, agent        string
	dir, title            any
	turns, changes, cards []object
	claimed               map[int]bool
}

type lanes map[string]*lane

func (lanes lanes) get(machine, agent string) *lane {
	key := machine + "\x00" + agent
	if lanes[key] == nil {
		lanes[key] = &lane{machine: machine, agent: agent, claimed: map[int]bool{}}
	}
	return lanes[key]
}

func address(row object) string { return str(row["agent"]) + "/" + str(row["session"]) }

func (lanes lanes) addTurn(machine string, raw object) {
	l := lanes.get(machine, address(raw))
	if raw["dir"] != nil {
		l.dir = raw["dir"]
	}
	t := selectFields(raw, "start", "end", "state", "last_seen", "text", "reply")
	for _, key := range []string{"text", "reply"} {
		if val, ok := raw[key].(string); ok {
			t[key] = clip(val, 400)
		} else {
			t[key] = nil
		}
	}
	t["landings"] = []object{}
	l.turns = append(l.turns, t)
}

func (l *lane) turnAt(at int64) (int, object) {
	if l != nil {
		for i := len(l.turns) - 1; i >= 0; i-- {
			if n, ok := integer(l.turns[i]["start"]); ok && n <= at {
				return i, l.turns[i]
			}
		}
	}
	return -1, nil
}

func (in *workInput) landingRow(l landing, c *change) object {
	row := selectFields(in.commits[l.commit], "subject", "files", "files_total")
	row["commit"], row["time"], row["shared"] = l.commit, l.at, nil
	if in.unshared != nil {
		row["shared"] = !in.unshared[l.commit]
	}
	row["conflicts"], row["rejected"] = c.conflicts, c.rejected
	return row
}

func (c *change) made() int64 {
	if len(c.versions) == 0 {
		return c.start
	}
	var latest int64
	for _, at := range c.versions {
		latest = max(at, latest)
	}
	return latest
}

func (c *change) row(id string) object {
	row := object{
		"change": id, "title": c.title, "start": c.start, "end": c.last, "open": c.open,
		"conflict": nil, "landings": []object{}, "turn": nil,
	}
	if c.conflict != nil {
		row["conflict"] = c.conflict
	}
	return row
}

func (in *workInput) addChange(lanes lanes, local, id string, c *change, commits map[string]object) {
	machine := cmp.Or(c.machine, local)
	var loose []object
	for _, l := range c.landings {
		row := in.landingRow(l, c)
		if commits[l.commit] == nil {
			commits[l.commit] = row
		}
		// 用记录版本的时间归属请求，排队可能把实际落地拖到下一轮。
		_, turn := lanes[machine+"\x00"+l.agent].turnAt(l.made)
		if turn != nil {
			turn["landings"] = append(rows(turn["landings"]), row)
		} else {
			loose = append(loose, row)
		}
	}
	if !c.open && len(loose) == 0 && len(c.landings) > 0 {
		return
	}
	l := lanes.get(machine, c.agent)
	_, turn := l.turnAt(c.made())
	row := c.row(id)
	row["landings"], row["turn"] = loose, turn["start"]
	l.changes = append(l.changes, row)
}

func (lanes lanes) name(machine string, sessions []object) {
	for _, s := range sessions {
		if l := lanes[machine+"\x00"+address(s)]; l != nil {
			if l.title == nil {
				l.title = s["title"]
			}
			if l.dir == nil {
				l.dir = s["dir"]
			}
		}
	}
}

func (lanes lanes) match(machine string, card object) *lane {
	if agent := str(card["agent"]); agent != "" {
		if l := lanes[machine+"\x00"+agent]; l != nil {
			return l
		}
	}
	dir := str(card["dir"])
	if dir == "" {
		return nil
	}
	var matched *lane
	for _, l := range lanes {
		if l.machine == machine && l.agent != "" && l.dir == dir {
			if matched != nil {
				return nil
			}
			matched = l
		}
	}
	return matched
}

func (l *lane) addCard(card object) {
	if _, ok := integer(card["start"]); !ok || card["auto"] != false {
		return
	}
	row := maps.Clone(card)
	for _, key := range []string{"machine", "requests", "reply", "turns_available"} {
		delete(row, key)
	}
	if actual, ok := row["actual"].([]any); ok {
		row["actual"] = actual[:min(len(actual), 100)]
	}
	l.cards = append(l.cards, obj(clipCard(row)))
}

func (in *workInput) isLocal(m object, flag string) bool {
	if in.local == nil {
		return false
	}
	if here, ok := m[flag].(bool); ok {
		return here
	}
	return m["machine"] == *in.local
}

func (in *workInput) machineRows(local string, reporting map[string]bool, ids []string) []object {
	var list []object
	listed := map[string]bool{}
	hasLocal := false
	reports := map[string]object{}
	for _, r := range in.reported {
		if id := str(r["machine"]); reports[id] == nil {
			reports[id] = r
		}
	}
	add := func(row object, here bool) {
		id := str(row["machine"])
		listed[id] = true
		hasLocal = hasLocal || here
		row["local"], row["turns"], row["sessions"] = here, here || reporting[id], nil
		report := reports[id]
		if sessions, ok := report["sessions"].([]any); ok {
			row["sessions"] = object{"at": report["sessions_at"], "count": len(sessions)}
		}
		list = append(list, row)
	}
	for _, m := range in.machines {
		if m["forgotten"] == true {
			continue
		}
		row := selectFields(m, "machine", "name", "site", "written", "main")
		far := in.distance[str(m["main"])+"\x00"+in.shared]
		row["ahead"], row["behind"] = far["ahead"], far["behind"]
		add(row, in.isLocal(m, "self"))
	}
	extra := func(id string, here bool) {
		add(object{"machine": id, "name": in.names[id], "site": nil, "written": nil, "main": nil, "ahead": nil, "behind": nil}, here)
	}
	if in.local != nil && !hasLocal {
		extra(local, true)
	}
	for _, id := range ids {
		if machine := in.changes[id].machine; machine != "" && !listed[machine] {
			extra(machine, false)
		}
	}
	slices.SortStableFunc(list, func(a, b object) int { return activeFirst(a["local"] == true, b["local"] == true) })
	return list
}

func (in *workInput) build() object {
	local := ""
	if in.local != nil {
		local = *in.local
	}
	lanes := lanes{}
	reporting := map[string]bool{}
	for _, t := range in.turns {
		lanes.addTurn(local, t)
	}
	for _, m := range in.reported {
		if in.isLocal(m, "local") {
			continue
		}
		id := str(m["machine"])
		if m["turns"] != nil {
			reporting[id] = true
		}
		for _, t := range rows(m["turns"]) {
			if end, ok := integer(t["end"]); !ok || end >= in.since {
				lanes.addTurn(id, t)
			}
		}
	}
	for _, l := range lanes {
		slices.SortStableFunc(l.turns, byTime("start"))
	}
	commits := map[string]object{}
	ids := sortedKeys(in.changes)
	for _, id := range ids {
		in.addChange(lanes, local, id, in.changes[id], commits)
	}
	for _, l := range lanes {
		for _, t := range l.turns {
			slices.SortStableFunc(rows(t["landings"]), byTime("time"))
		}
	}
	lanes.name(local, in.titles)
	for _, m := range in.reported {
		lanes.name(str(m["machine"]), rows(m["sessions"]))
	}
	tasks := in.tasks(lanes, local, ids, commits)
	var sessions []object
	for _, key := range sortedKeys(lanes) {
		l := lanes[key]
		slices.SortStableFunc(l.cards, byTime("start"))
		agent, session, _ := strings.Cut(l.agent, "/")
		sessions = append(sessions, object{
			"machine": l.machine, "agent": agent, "session": session, "dir": l.dir,
			"title": l.title, "turns": l.turns, "changes": l.changes, "cards": l.cards,
		})
	}
	return object{
		"ok": true, "time": in.now, "since": in.since, "repo": in.repo,
		"recording": in.turns != nil, "has_overview": in.local != nil,
		"has_conflicts": in.local != nil,
		"machines":      in.machineRows(local, reporting, ids), "sessions": sessions,
		"tasks": tasks, "decisions": in.decisions, "errors": in.errors,
	}
}
