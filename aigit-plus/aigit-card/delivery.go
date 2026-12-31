package main

import (
	"reflect"
	"slices"
	"strings"

	kit "github.com/hrhgit/aigit/aigit-plus/aigit-go-kit"
)

func (r repository) tree(id string) (string, error) { return r.gitText("rev-parse", id+"^{tree}") }
func (r repository) inLanding(base, version, commit string) bool {
	tree, err := r.tree(commit)
	if err != nil {
		return false
	}
	var answer struct {
		Tree      *string  `json:"tree"`
		Conflicts []string `json:"conflicts"`
	}
	err = kit.Request(r.work, object{"op": "merge", "base": base, "tree": tree, "theirs": version, "on_disk": true}, &answer)
	return err == nil && equal(answer.Tree, &tree) && len(answer.Conflicts) == 0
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

func (d delivery) covers(r repository, tr *transfer, landed []string) bool {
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

func (c *card) receivedLanding(r repository, changes []change) bool {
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
			if ch.follows(r, anchor, l.Version) && r.inLanding(tr.Base, *tr.Version, l.MainCommit) {
				c.localDelivery.add(l)
				return true
			}
		}
	}
	return false
}
