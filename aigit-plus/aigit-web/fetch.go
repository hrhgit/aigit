package main

import (
	"fmt"
	"maps"
	"strings"
	"sync"

	webkit "github.com/hrhgit/aigit/aigit-plus/aigit-web-kit"
)

const mainRef = "refs/aigit/main"
const maxFiles = webkit.MaxFiles

type files struct {
	names []string
	total int
}

type fetchCache struct {
	machine             *string
	files               map[string]files
	culprits            map[string]object
	plugins             plugins
	work                workCache
	lastState, lastWork string
}

func newCache(machine *string) *fetchCache {
	return &fetchCache{machine: machine, plugins: plugins{}, files: map[string]files{}, culprits: map[string]object{}, work: newWorkCache()}
}

type raw struct {
	machine              *string
	plugins              plugins
	files                map[string]files
	open, dirs, landings []object
	changes, older       map[string]object
	queue                object
	errors               []object
}

func failure(what string, err error) object { return object{"what": what, "message": err.Error()} }

func (r *raw) take(what string, got result, key string) []object {
	if got.err == nil {
		if _, ok := got.value[key].([]any); !ok {
			got.err = fmt.Errorf("回答缺少 %s", key)
		}
	}
	if got.err != nil {
		r.errors = append(r.errors, failure(what, got.err))
		return nil
	}
	return rows(got.value[key])
}

func (s source) fetch(cache *fetchCache, full bool) *raw {
	r := &raw{machine: cache.machine, files: cache.files, plugins: cache.plugins, changes: map[string]object{}, older: map[string]object{}}
	var changes, dirs, queue result
	var landErr error
	var group sync.WaitGroup
	if full {
		group.Go(func() { s.refreshPlugins(cache.plugins, true) })
	}
	group.Go(func() {
		changes = s.query(`{"protocol":2,"op":"changes","open":true,"with":["dir","conflicts"]}`, "request")
	})
	group.Go(func() { dirs = s.query("", "dirs") })
	group.Go(func() { queue = s.query("", "queue", "ls") })
	group.Go(func() { r.landings, landErr = s.landings() })
	if cache.machine == nil {
		group.Go(func() {
			main := s.query(`{"protocol":2,"op":"main"}`, "request")
			if id := str(main.value["machine"]); id != "" {
				cache.machine = &id
				r.machine = &id
			}
		})
	}
	group.Wait()
	r.open = r.take("changes", changes, "changes")
	r.dirs = r.take("dirs", dirs, "dirs")
	if r.take("queue", queue, "entries") != nil {
		r.queue = queue.value
	}
	if landErr != nil {
		r.errors = append(r.errors, failure("landings", landErr))
	}
	for _, c := range r.open {
		if id := str(c["id"]); id != "" {
			r.changes[id] = c
		}
	}
	group.Go(func() { s.fetchFiles(r) })
	s.culprits(r, cache.culprits)
	group.Wait()
	return r
}

func (s source) fetchFiles(r *raw) {
	open := map[string]string{}
	for _, c := range r.open {
		latest := obj(c["latest"])
		id, base := str(latest["commit"]), str(latest["base"])
		if id != "" && base != "" {
			open[id] = base
		}
	}
	if len(r.files) > 4*max(len(open), 16) {
		maps.DeleteFunc(r.files, func(id string, _ files) bool { return open[id] == "" })
	}
	var missing []string
	var input strings.Builder
	for _, id := range sortedKeys(open) {
		if _, ok := r.files[id]; !ok {
			missing = append(missing, id)
			input.WriteString(id + " " + open[id] + "\n")
		}
	}
	if len(missing) == 0 {
		return
	}
	out, err := s.git.Run([]byte(input.String()), "diff-tree", "--stdin", "--always", "--format=%x00%H", "--name-only", "--no-ext-diff", "--no-relative", "--no-renames", "-r", "-z")
	if err != nil {
		r.errors = append(r.errors, failure("files", err))
		return
	}
	records := strings.Split(strings.TrimLeft(string(out), "\x00"), "\x00\x00")
	for i, id := range missing {
		if i >= len(records) {
			break
		}
		fields := strings.Split(strings.TrimSuffix(records[i], "\x00"), "\x00")
		if fields[0] != id {
			break
		}
		paths := fields[1:]
		if len(paths) > 0 {
			paths[0] = strings.TrimPrefix(paths[0], "\n")
		}
		r.files[id] = files{paths[:min(len(paths), maxFiles)], len(paths)}
	}
}

const landingFormat = "--format=%H%x1f%P%x1f%ct%x1f%an%x1f%ae%x1f%s%x1f%(trailers:key=Aigit-Change,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Version,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Machine,valueonly,separator=%x1d)%x1f%(trailers:key=Aigit-Agent,valueonly,separator=%x1d)%x1f%N%x1e"

func trailer(value string) any {
	var last any
	for v := range strings.SplitSeq(value, "\x1d") {
		if text := strings.TrimSpace(v); text != "" {
			last = text
		}
	}
	return last
}

type step struct {
	row     object
	parents []string
}

func (s source) log(args ...string) ([]step, error) {
	out, err := s.git.Run(nil, append([]string{"log", "--notes=aigit", landingFormat}, args...)...)
	if err != nil {
		return nil, err
	}
	var records []step
	for rec := range strings.SplitSeq(string(out), "\x1e") {
		f := strings.Split(strings.TrimLeft(rec, "\r\n"), "\x1f")
		if len(f) < 11 {
			continue
		}
		row := object{
			"commit": f[0], "author": f[3], "subject": f[5], "change": trailer(f[6]),
			"version": trailer(f[7]), "who": nil, "time": nil, "note": nil,
		}
		if n, err := parseInt(f[2]); err == nil {
			row["time"] = n
		}
		if note := strings.TrimSpace(f[10]); note != "" {
			row["note"] = note
		}
		machine, agent := str(trailer(f[8])), trailer(f[9])
		parts := strings.Fields(machine)
		if len(parts) > 1 || agent != nil {
			who := object{"name": f[3], "email": f[4], "machine": nil, "machine_id": nil, "agent": agent}
			if len(parts) > 1 {
				who["machine_id"] = parts[0]
				who["machine"] = strings.TrimSpace(machine[len(parts[0]):])
			}
			row["who"] = who
		}
		records = append(records, step{row, strings.Fields(f[1])})
	}
	return records, nil
}

func (s source) landings() ([]object, error) {
	head, err := s.git.ReadRef(mainRef)
	if err != nil {
		return nil, err
	}
	if head == nil {
		return []object{}, nil
	}
	steps, err := s.log(fmt.Sprintf("-n%d", max(s.cfg.landings, 1)), "--first-parent", *head)
	if err != nil {
		return nil, err
	}
	list := make([]object, 0, len(steps))
	for _, step := range steps {
		list = append(list, step.row)
		if len(step.parents) < 2 {
			continue
		}
		args := append([]string{"--topo-order", fmt.Sprintf("-n%d", max(s.cfg.landings, 256))}, step.parents[1:]...)
		side, err := s.log(append(args, "--not", step.parents[0])...)
		if err != nil {
			return nil, err
		}
		for _, other := range side {
			list = append(list, other.row)
		}
	}
	return list, nil
}

func pruneCulprits(cache, active map[string]object) {
	if len(cache) > 256 {
		maps.DeleteFunc(cache, func(id string, _ object) bool { return active[id] == nil })
	}
}

func (s source) culprits(r *raw, cache map[string]object) {
	needed := map[string]bool{}
	for _, f := range rows(r.plugins["test"].value["failures"]) {
		needed[str(obj(f["culprit"])["commit"])] = true
	}
	for _, hit := range rows(r.plugins["crosscheck"].value["hits"]) {
		if other := str(hit["other"]); other != "" && hit["active"] == true && r.changes[other] == nil {
			needed[str(hit["other_landing"])] = true
		}
	}
	for _, row := range r.landings {
		delete(needed, str(row["commit"]))
	}
	var missing []string
	for _, id := range sortedKeys(needed) {
		if validID(id) && cache[id] == nil {
			missing = append(missing, id)
		}
	}
	if len(missing) > 0 {
		steps, _ := s.log(append([]string{"--no-walk=unsorted", "--ignore-missing"}, missing...)...)
		for _, step := range steps {
			cache[str(step.row["commit"])] = step.row
		}
	}
	for id := range needed {
		if row := cache[id]; row != nil {
			r.older[id] = row
		}
	}
	pruneCulprits(cache, r.older)
}
