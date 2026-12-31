package main

import (
	"reflect"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) tree(id string) (string, error) { return r.gitText("rev-parse", id+"^{tree}") }

// 只在确有前版需要核对时开 Git。树和合并结果只在本轮查询内复用。
type landingChecks struct {
	*history
	reader *kit.TreeReader
	trees  map[string]string
}

type landingMerge struct{ base, version, tree string }

func (r *landingChecks) close() {
	if r.reader != nil {
		r.reader.Close()
	}
}

// 把一版的改动合到落地树上，看它在不在里面。
type landingMatch struct {
	tree, merged string
	conflicts    []string
}

func (r *landingChecks) match(base, version, commit string) *landingMatch {
	if r.reader == nil {
		reader, err := r.git.OpenTrees()
		if err != nil {
			return nil
		}
		r.reader = reader
		r.trees = map[string]string{}
	}
	tree, ok := r.trees[commit]
	if !ok {
		var err error
		tree, err = r.reader.Tree(commit)
		if err != nil {
			return nil
		}
		r.trees[commit] = tree
	}
	key := landingMerge{base, version, tree}
	if found, ok := r.matches[key]; ok {
		return found
	}
	var answer struct {
		Tree      string   `json:"tree"`
		Conflicts []string `json:"conflicts"`
	}
	err := kit.Request(r.work, object{"op": "merge", "base": base, "tree": tree, "theirs": version, "on_disk": true}, &answer)
	if err != nil {
		return nil
	}
	if r.matches == nil {
		r.matches = map[landingMerge]*landingMatch{}
	}
	found := &landingMatch{tree, answer.Tree, answer.Conflicts}
	r.matches[key] = found
	return found
}

// 后一版可以删掉前一版的内容。把前版合到落地树上，树不变才算带上了。
func (r *landingChecks) inLanding(base, version, commit string) bool {
	m := r.match(base, version, commit)
	return m != nil && len(m.conflicts) == 0 && m.merged == m.tree
}

// 同一目录里接着改了同几行，合回去就会冲突，说明旧内容已被新内容取代。
// 能干净合回去的是被丢掉的，文件整个没了的也不算取代。
func (r *landingChecks) rewritten(base, version, commit string) bool {
	m := r.match(base, version, commit)
	if m == nil || len(m.conflicts) == 0 {
		return false
	}
	changed, err := r.diffNames(m.tree, m.merged)
	if err != nil || slices.ContainsFunc(changed, func(p string) bool { return !slices.Contains(m.conflicts, p) }) {
		return false
	}
	kept, err := r.git.Run(nil, append([]string{"ls-tree", "-z", "--name-only", m.tree, "--"}, m.conflicts...)...)
	return err == nil && strings.Count(string(kept), "\x00") == len(m.conflicts)
}

func (r repository) diffNames(from, to string) ([]string, error) {
	data, err := r.git.Run(nil, "diff-tree", "--no-commit-id", "--name-only", "--no-renames", "-r", "-z", from, to)
	if err != nil || len(data) == 0 {
		return nil, err
	}
	return strings.Split(strings.TrimSuffix(string(data), "\x00"), "\x00"), nil
}

func (d *delivery) add(l landedVersion) {
	if d != nil {
		*d = append(*d, landing{&l.Version, l.MainCommit})
	}
}

func (d delivery) covers(r *landingChecks, tr *transfer, landed []string) bool {
	for _, l := range d {
		if r.inLanding(tr.Base, *tr.Version, l.Commit) {
			return true
		}
	}
	paths, err := r.diffNames(tr.Base, *tr.Version)
	if err != nil {
		return false
	}
	remaining := map[string]bool{}
	for _, p := range paths {
		remaining[p] = true
	}
	for _, id := range landed {
		paths, err := r.diffNames(id+"^", id)
		if err != nil {
			return false
		}
		for _, p := range paths {
			delete(remaining, p)
		}
		if len(remaining) == 0 {
			break
		}
	}
	return len(remaining) == 0
}

func (d delivery) status(r repository, t *trunk) string {
	result := "ready"
	for _, l := range d {
		st := t.status(r, l.Commit)
		if st == "ready" {
			continue
		}
		v := value(l.Version)
		if l.Version == nil && st != "waiting" {
			msg, err := r.gitText("show", "-s", "--format=%B", l.Commit)
			if err != nil {
				return "waiting"
			}
			v = lastTrailer(msg, "Aigit-Version")
		}
		if v != "" && t.hasRelanding(r, v) {
			continue
		}
		if st != "waiting" {
			return st
		}
		result = st
	}
	return result
}

func (c *card) completeDelivery() *delivery {
	if c.Reason != done || len(c.pending) > 0 {
		return nil
	}
	if c.machine != nil || c.On != nil {
		return c.Delivery
	}
	if c.localDelivery == nil {
		return nil
	}
	d := slices.Clone(*c.localDelivery)
	if c.Handoff != nil {
		for _, r := range c.Handoff.History {
			switch {
			case r.DeliveryUnknown:
				return nil
			case r.Delivery != nil:
				d = append(d, *r.Delivery...)
			case len(r.Landed) > 0:
				for _, id := range r.Landed {
					d = append(d, landing{Commit: id})
				}
			case len(r.Actual) > 0 && len(r.Pending) == 0:
				return nil
			}
		}
	}
	return &d
}

func (c *card) deliveryFor(worker *card) *delivery {
	d := c.completeDelivery()
	if worker == c || worker.older(c) {
		return d
	}
	if c.Reason != done || worker.Reason != done || !equal(c.End, worker.End) || !equal(c.Result, worker.Result) || !reflect.DeepEqual(c.ExecutionResults, worker.ExecutionResults) || len(worker.pending) > 0 {
		return nil
	}
	if next := worker.completeDelivery(); next != nil && !reflect.DeepEqual(d, next) {
		merged := slices.Clone(value(d))
		for _, l := range *next {
			if !slices.ContainsFunc(merged, func(v landing) bool { return equal(v.Version, l.Version) && v.Commit == l.Commit }) {
				merged = append(merged, l)
			}
		}
		return &merged
	}
	return d
}

func (ch change) follows(r repository, anchor int, v string) bool {
	at := slices.IndexFunc(ch.Versions, func(i version) bool { return i.Commit == v })
	for at > anchor {
		msg, err := r.gitText("show", "-s", "--format=%B", ch.Versions[at].Commit)
		if err != nil {
			return false
		}
		prior := lastTrailer(msg, "Aigit-Previous")
		offset := slices.IndexFunc(ch.Versions[anchor:at], func(i version) bool { return i.Commit == prior })
		if offset < 0 {
			return false
		}
		at = anchor + offset
	}
	return at == anchor
}

func (c *card) receivedLanding(r *landingChecks, changes []change) bool {
	tr := c.Handoff
	if tr.Received == nil {
		return false
	}
	for _, ch := range changes {
		if ch.ID != tr.Received.Change {
			continue
		}
		anchor := slices.IndexFunc(ch.Versions, func(v version) bool { return v.Commit == tr.Received.Version })
		if anchor < 0 {
			return false
		}
		for _, l := range slices.Backward(ch.Landings) {
			if ch.follows(r.repository, anchor, l.Version) && r.inLanding(tr.Base, *tr.Version, l.MainCommit) {
				c.localDelivery.add(l)
				return true
			}
		}
	}
	return false
}
