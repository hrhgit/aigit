package main

func (r *raw) dirRow(id string, path any) object {
	row := object{
		"dir": path, "branch": nil, "change": nil, "title": nil, "who": nil,
		"who_text": nil, "version": nil, "version_seq": nil, "files": []string{},
		"files_total": 0, "conflicts": 0, "versions": 0, "landed": 0, "updated": nil,
		"gone": false, "agent": nil, "state": nil,
	}
	if id == "" {
		return row
	}
	c := r.changes[id]
	latest := obj(c["latest"])
	row["change"], row["title"], row["who"], row["who_text"] = id, c["title"], c["who"], whoText(c["who"], str(c["name"]))
	row["conflicts"], row["versions"], row["landed"] = c["conflict_count"], c["version_count"], c["landing_count"]
	row["updated"], row["version"], row["version_seq"] = latest["created"], latest["commit"], latest["seq"]
	if f, ok := r.files[str(latest["commit"])]; ok {
		row["files"], row["files_total"] = f.names, f.total
	} else if latest["commit"] != nil || c == nil {
		row["files"], row["files_total"] = nil, nil
	}
	return row
}

func addAgent(row, dir object) {
	if row["dir"] == nil {
		return
	}
	if dir == nil {
		row["agent"], row["state"] = object{}, "none"
		return
	}
	a := selectFields(dir, "session", "session_ended", "last_hook", "idle", "blocked", "main_conflict")
	held := rows(dir["held"])
	todos := 0
	for _, h := range held {
		if h["todo"] == true {
			todos++
		}
	}
	alarms := len(rows(dir["alarms"]))
	a["alarms"], a["held"], a["todos"] = alarms, len(held), todos
	row["agent"] = a
	switch {
	case a["session"] == nil || a["session_ended"] != nil:
		row["state"] = "none"
	case alarms > 0 || a["main_conflict"] != nil || todos > 0:
		row["state"] = "stuck"
	case a["idle"] != nil:
		row["state"] = "idle"
	default:
		row["state"] = "busy"
	}
}

func machineRow(id any, local bool, dirs []object, report object) object {
	row := object{"machine": id, "name": nil, "local": local, "dirs": dirs}
	for _, d := range dirs {
		if name := obj(d["who"])["machine"]; name != nil {
			row["name"] = name
			break
		}
	}
	if report != nil {
		if name := str(report["name"]); name != "" {
			row["name"] = name
		}
		sync := selectFields(report, "written", "main", "synced_shared", "stale", "forgotten", "facts")
		sync["missing"] = report["missing_on_remote"]
		row["sync"] = sync
	}
	return row
}

func (r *raw) machines() []object {
	var local, unknown []object
	remotes := map[string][]object{}
	seen := map[string]bool{}
	agent := r.plugins["agent"].value
	agents := map[string]object{}
	for _, d := range rows(agent["dirs"]) {
		agents[str(d["dir"])] = d
	}
	addLocal := func(row object) {
		if agent != nil {
			addAgent(row, agents[str(row["dir"])])
		}
		local = append(local, row)
	}
	for _, d := range r.dirs {
		id := str(d["change"])
		row := r.dirRow(id, d["dir"])
		row["branch"] = d["branch"]
		addLocal(row)
		seen[id] = true
	}
	for _, c := range r.open {
		id := str(c["id"])
		if id == "" || seen[id] || c["state"] != "open" {
			continue
		}
		d := obj(c["dir"])
		machine := str(d["machine"])
		row := r.dirRow(id, d["path"])
		row["gone"] = d["gone"]
		switch {
		case r.machine != nil && machine == *r.machine:
			addLocal(row)
		case machine != "":
			remotes[machine] = append(remotes[machine], row)
		default:
			unknown = append(unknown, row)
		}
	}
	reports := map[string]object{}
	for _, m := range rows(r.plugins["multi"].value["machines"]) {
		id := str(m["machine"])
		if id == "" {
			continue
		}
		reports[id] = m
		if m["forgotten"] == true {
			continue
		}
		if r.machine != nil && id == *r.machine {
			if local == nil {
				local = []object{}
			}
		} else if remotes[id] == nil {
			remotes[id] = []object{}
		}
	}
	var list []object
	if local != nil {
		var id any
		var report object
		if r.machine != nil {
			id = *r.machine
			report = reports[*r.machine]
		}
		list = append(list, machineRow(id, true, local, report))
	}
	for _, id := range sortedKeys(remotes) {
		list = append(list, machineRow(id, false, remotes[id], reports[id]))
	}
	if unknown != nil {
		list = append(list, machineRow(nil, false, unknown, nil))
	}
	return list
}
