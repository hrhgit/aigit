package main

import (
	"cmp"
	"maps"
	"slices"
	"strings"
	"unicode"
)

func whoText(value any, name string) string {
	who := obj(value)
	text := str(who["name"])
	if text == "" {
		return name
	}
	if machine := str(who["machine"]); machine != "" {
		text += "@" + machine
	}
	if agent := str(who["agent"]); agent != "" {
		host, session, _ := strings.Cut(agent, "/")
		text += "/" + host
		if session != "" {
			text += "#" + clip(session, 4)
		}
	}
	return text
}

func (r *raw) brief(id string) object {
	c := r.changes[id]
	return object{"change": id, "title": c["title"], "who": c["who"], "who_text": whoText(c["who"], str(c["name"])), "dir": obj(c["dir"])["path"]}
}

func (r *raw) landing(commit, change string) object {
	if commit != "" {
		for _, l := range r.landings {
			if l["commit"] == commit {
				return l
			}
		}
		if row := r.older[commit]; row != nil {
			return row
		}
	}
	if change != "" {
		for _, l := range r.landings {
			if l["change"] == change {
				return l
			}
		}
		for _, id := range sortedKeys(r.older) {
			if l := r.older[id]; l["change"] == change {
				return l
			}
		}
	}
	return nil
}

func (r *raw) withLanding(change string, landing object) object {
	b := r.brief(change)
	if b["who"] == nil && landing["who"] != nil {
		b["who"] = landing["who"]
		b["who_text"] = whoText(b["who"], str(landing["author"]))
	} else if b["who_text"] == "" {
		b["who_text"] = str(landing["author"])
	}
	if b["title"] == nil {
		b["title"] = landing["subject"]
	}
	return b
}

func (r *raw) view(now int64) object {
	var list []object
	for _, name := range sortedKeys(r.plugins) {
		p := r.plugins[name]
		item := object{"name": name, "state": "ok", "error": nil}
		if p.err != nil {
			r.errors = append(r.errors, failure(name+" status", p.err))
			item["state"], item["error"] = "failed", p.err.Error()
		} else if p.value == nil {
			item["state"] = "missing"
		}
		list = append(list, item)
	}
	var sync any
	if m := r.plugins["multi"].value; m != nil {
		row := selectFields(m, "remote", "running", "paused", "offline_since", "notification")
		maps.Copy(row, selectFields(obj(m["trunk"]), "shared", "relation"))
		sync = row
	}
	main := r.mainLine()
	alarms, held := r.alerts()
	return object{
		"ok": true, "time": now, "machines": r.machines(), "sync": sync,
		"cards":            r.plugins["card"].value["sent"],
		"dispatch_running": r.plugins["dispatch"].value["running"],
		"conflicts":        r.conflicts(), "crosscheck": r.crosscheck(), "main": main,
		"alarms": alarms, "held": held, "decisions": r.decisions(alarms, main),
		"plugins": list, "errors": r.errors,
	}
}

func (r *raw) conflicts() []object {
	seen := map[[2]string]bool{}
	var list []object
	for _, id := range sortedKeys(r.changes) {
		for _, c := range rows(r.changes[id]["conflicts"]) {
			other := str(c["with"])
			key := [2]string{min(id, other), max(id, other)}
			if seen[key] {
				continue
			}
			seen[key] = true
			row := object{"a": r.brief(id), "b": nil, "paths": c["paths"], "since": c["since"]}
			if other != "" {
				row["b"] = r.brief(other)
			}
			list = append(list, row)
		}
	}
	return list
}

func (r *raw) crosscheck() any {
	cc := r.plugins["crosscheck"].value
	if cc == nil {
		return nil
	}
	var out []object
	for _, h := range rows(cc["hits"]) {
		if h["active"] != true {
			continue
		}
		id := str(h["change"])
		a := r.withLanding(id, r.landing(str(h["landing"]), id))
		row := object{"a": a, "b": nil, "kind": h["kind"], "key": h["key"], "file": obj(h["at"])["file"], "text": h["text"], "since": h["first_seen"]}
		if other := str(h["other"]); other != "" {
			row["b"] = r.withLanding(other, r.landing(str(h["other_landing"]), other))
		}
		out = append(out, row)
	}
	return out
}

func (r *raw) mainLine() object {
	main := object{"commit": nil, "queue": nil, "landings": nil, "tests": nil}
	if r.queue != nil {
		var entries []object
		for _, e := range rows(r.queue["entries"]) {
			row := selectFields(e, "entry", "state", "message", "reason", "detail", "enqueued", "updated", "attempts")
			row["change"] = nil
			if id := str(e["change"]); id != "" {
				row["change"] = r.brief(id)
			}
			entries = append(entries, row)
		}
		main["queue"] = entries
	}
	var landings []object
	for _, c := range r.landings {
		row := maps.Clone(c)
		author := str(c["author"])
		if c["who"] != nil {
			row["who_text"] = whoText(c["who"], author)
		} else if id := str(c["change"]); id != "" {
			b := r.brief(id)
			row["who"], row["who_text"] = b["who"], cmp.Or(str(b["who_text"]), author)
		}
		row["tests"] = noteTests(str(c["note"]))
		landings = append(landings, row)
	}
	if r.landings != nil {
		main["landings"] = landings
	}
	if len(landings) > 0 {
		main["commit"] = landings[0]["commit"]
	}
	main["tests"] = r.tests(landings)
	return main
}

// 只看空行分段的最后一条 tests 标题。其余文字原样给页面。
func noteTests(note string) any {
	var outcome any
	first := true
	for line := range strings.SplitSeq(note, "\n") {
		if strings.TrimSpace(line) == "" {
			first = true
			continue
		}
		if !first {
			continue
		}
		first = false
		rest, ok := strings.CutPrefix(line, "tests：")
		if !ok {
			rest, ok = strings.CutPrefix(line, "tests:")
			if !ok || rest != "" && strings.TrimLeftFunc(rest, unicode.IsSpace) == rest {
				continue
			}
		}
		outcome = nil
		for _, state := range []string{"pass", "fail", "flaky"} {
			if strings.HasPrefix(strings.TrimSpace(rest), state) {
				outcome = state
			}
		}
	}
	return outcome
}

func (r *raw) tests(landings []object) any {
	t := r.plugins["test"].value
	if t == nil {
		for i, c := range landings {
			if c["tests"] != nil {
				result := object{
					"source": "note", "state": c["tests"], "tested": c["commit"], "passed": nil,
					"running": nil, "untested": i, "failures": []object{}, "configured": nil,
					"note": c["note"],
				}
				if c["tests"] == "pass" {
					result["passed"] = c["commit"]
				}
				return result
			}
		}
		return nil
	}
	state := "unknown"
	if tested := str(t["last_tested"]); tested != "" && t["last_passed"] == tested {
		state = "pass"
	}
	var failures []object
	for _, item := range rows(t["failures"]) {
		f := maps.Clone(item)
		delete(f, "output_tail")
		f["culprit_landing"] = r.culprit(obj(item["culprit"]))
		if f["state"] != "flaky" {
			state = "fail"
		} else if state != "fail" {
			state = "flaky"
		}
		failures = append(failures, f)
	}
	return object{
		"source": "aigit-test", "state": state, "tested": t["last_tested"],
		"shared": t["shared"], "passed": t["last_passed"], "running": t["running"],
		"untested": obj(t["untested"])["count"], "failures": failures,
		"configured": t["configured"],
	}
}

func (r *raw) culprit(c object) any {
	commit := str(c["commit"])
	if commit == "" {
		return nil
	}
	row := object{"commit": commit, "change": nil, "external": c["external"] == true, "fixer": nil}
	l := r.landing(commit, "")
	id := cmp.Or(str(c["change"]), str(l["change"]))
	if id == "" {
		return row
	}
	brief := r.withLanding(id, l)
	if brief["dir"] == nil {
		brief["dir"] = c["dir"]
	}
	row["change"], row["subject"] = brief, l["subject"]
	if r.changes[id]["state"] == "open" {
		row["fixer"] = r.brief(id)
	}
	return row
}

func (r *raw) alerts() ([]object, []object) {
	var alarms, held []object
	for _, a := range rows(r.queue["alarms"]) {
		alarms = append(alarms, object{"kind": a["alarm"], "plugin": a["by"], "text": a["text"], "since": a["first_seen"]})
	}
	for _, name := range sortedKeys(r.plugins) {
		v := r.plugins[name].value
		take := func(m object, onlyRepo bool) {
			for _, a := range rows(m["alarms"]) {
				if onlyRepo && a["dir"] != nil {
					continue
				}
				row := maps.Clone(a)
				row["plugin"] = name
				if row["dir"] == nil && m["dir"] != nil {
					row["dir"] = m["dir"]
				}
				alarms = append(alarms, row)
			}
			if !onlyRepo {
				for _, item := range rows(m["held"]) {
					row := maps.Clone(item)
					row["plugin"] = name
					held = append(held, row)
				}
			}
		}
		for _, d := range rows(v["dirs"]) {
			take(d, false)
		}
		switch v["dirs"].(type) {
		case []any, []object:
			take(v, true)
		default:
			take(v, false)
		}
	}
	newest := func(a, b object) int { return byTime("since")(b, a) }
	slices.SortStableFunc(alarms, newest)
	slices.SortStableFunc(held, newest)
	return alarms, held
}
